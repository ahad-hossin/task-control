//! The apps that are installed.
//!
//! Every text here was written by other programs: cleaned and cut, and no path on the network is
//! ever looked at.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use windows::core::HSTRING;
use windows::ApplicationModel::{Package, PackageSignatureKind};

use super::command::{all_gone_or, Env};
use super::{App, How, Origin, ENTRIES, ENTRIES_32};
use crate::apps::clean;
use crate::recorder::Shared;
use crate::reg::{self, Root};
use crate::system::startup::{file_of, is_awake};
use crate::uninstall::run::Desk;
use crate::{open, single};

/// Entries read from one place, so that a flood of them cannot keep the list busy.
const MOST: usize = 5_000;
const NAME: usize = 200;
/// Longer commands are not run: what starts them takes less than 8,191 characters.
const COMMAND: usize = 7_000;

// `How::Refused` is told apart by its English, and shown by `lang::get`.
const NO_REMOVE: &str = n!("Its maker does not allow this");
pub(super) const NO_COMMAND: &str = n!("Its entry names no uninstaller");
const TOO_LONG: &str = n!("Its uninstall command is too long");
const NETWORK: &str = n!("Its uninstaller is on the network");

/// An entry as the registry has it.
#[derive(Default)]
struct Raw {
    name: String,
    publisher: String,
    version: String,
    size_kb: Option<u32>,
    date: String,
    icon: String,
    location: String,
    uninstall: String,
    quiet: String,
    release: String,
    msi: bool,
    no_remove: bool,
    system: bool,
    parent: bool,
}

/// Those with an uninstall entry of the PC or of the desktop user.
pub fn registry(desk: &Desk) -> Result<Vec<App>, String> {
    let list = format!(r"{}\{ENTRIES}", desk.sid);
    let places = [
        (Origin::Machine, Root::Machine, ENTRIES),
        (Origin::Machine32, Root::Machine, ENTRIES_32),
        (Origin::User, Root::Users, list.as_str()),
    ];
    // Without it a name in an entry stays as it is, and nothing is said to be gone.
    let user = Env::user(desk).unwrap_or_default();
    let machine = Env::machine();
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    for (origin, root, base) in places {
        let keys = reg::subkeys(root, base).map_err(|e| e.message())?;
        let env = match origin {
            Origin::User => &user,
            _ => &machine,
        };
        for key in keys.into_iter().take(MOST) {
            let raw = read(root, &format!(r"{base}\{key}"));
            // The same app often has an entry in two places.
            let twice = (raw.name.clone(), raw.version.clone(), raw.uninstall.clone());
            if let Some(app) = app(origin, &key, raw, env) {
                if seen.insert(twice) {
                    apps.push(app);
                }
            }
        }
    }
    Ok(apps)
}

/// A value that is missing, unreadable or of another type counts as not there.
fn read(root: Root, key: &str) -> Raw {
    let text = |name| {
        reg::text(root, key, name)
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let number = |name| reg::number(root, key, name).ok().flatten();
    let name = text("DisplayName");
    // Most keys without a name are no apps: nothing more is read of them.
    if name.is_empty() {
        return Raw::default();
    }
    Raw {
        name,
        publisher: text("Publisher"), // lang: no
        version: text("DisplayVersion"),
        size_kb: number("EstimatedSize"),
        date: text("InstallDate"),
        icon: text("DisplayIcon"),
        location: text("InstallLocation"),
        uninstall: text("UninstallString"),
        quiet: text("QuietUninstallString"),
        release: text("ReleaseType"),
        msi: number("WindowsInstaller") == Some(1),
        no_remove: number("NoRemove") == Some(1),
        system: number("SystemComponent") == Some(1),
        parent: !text("ParentKeyName").is_empty() || !text("ParentDisplayName").is_empty(),
    }
}

/// `None`: an entry that is not shown.
fn app(origin: Origin, key: &str, raw: Raw, env: &Env) -> Option<App> {
    let name = clean(&raw.name, NAME);
    let release = raw.release.to_ascii_lowercase();
    let patch = key.len() > 2
        && key.get(..2).is_some_and(|k| k.eq_ignore_ascii_case("KB"))
        && key.bytes().skip(2).all(|b| b.is_ascii_digit());
    let ours = crate::setup::ENTRY.rsplit('\\').next();
    if name.is_empty()
        || raw.system
        || raw.parent
        || patch
        || release.contains("update")
        || release.contains("hotfix")
        || ours.is_some_and(|o| key.eq_ignore_ascii_case(o))
    {
        return None;
    }
    let command = raw.command();
    let how = how_of(key, &raw, env);
    let icon = icon_file(&raw.icon, env);
    let folder = folder_of(&raw.location, icon.as_deref(), command, env);
    let named = folder
        .as_ref()
        .is_some_and(|f| *f == path_in(&raw.location, env));
    Some(App {
        id: super::id(origin, key),
        origin,
        name,
        publisher: clean(&raw.publisher, NAME),
        version: clean(&raw.version, 64),
        size: raw.size_kb.filter(|&k| k > 0).map(|k| u64::from(k) * 1024),
        date: date(&raw.date),
        last_used: None,
        icon,
        folder,
        named,
        how,
    })
}

impl Raw {
    fn command(&self) -> &str {
        match self.uninstall.trim() {
            "" => self.quiet.trim(),
            c => c,
        }
    }
}

/// How the app of an entry would go now. `key`: the whole of it, below `root`.
pub(super) fn how_now(root: Root, key: &str, env: &Env) -> How {
    let name = key.rsplit('\\').next().unwrap_or_default();
    how_of(name, &read(root, key), env)
}

fn how_of(key: &str, raw: &Raw, env: &Env) -> How {
    if raw.no_remove {
        How::Refused(NO_REMOVE)
    } else if raw.msi && is_guid(key) {
        How::Msi(key.into())
    } else {
        how(raw.command(), env)
    }
}

fn how(command: &str, env: &Env) -> How {
    if command.is_empty() {
        return How::Refused(NO_COMMAND);
    }
    if command.encode_utf16().count() > COMMAND || command.contains('\0') {
        return How::Refused(TOO_LONG);
    }
    let Some(full) = env.expand(command) else {
        return How::Command(command.into()); // only its user knows what it means
    };
    let start = full.trim_start_matches([' ', '"']);
    if start.starts_with(r"\\") || start.starts_with("//") {
        return How::Refused(NETWORK);
    }
    // "Gone" is only said if all that Windows could start is: not on a drive that is away or asleep.
    let drive = start
        .get(..3)
        .filter(|d| d.ends_with(r":\") || d.ends_with(":/"));
    let away = drive.is_some_and(|d| !is_awake(Path::new(d)));
    if !away && all_gone_or(&full, &|_| false) {
        How::Missing
    } else {
        How::Command(command.into())
    }
}

fn is_guid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b.iter().enumerate().all(|(i, &c)| match i {
            0 => c == b'{',
            37 => c == b'}',
            9 | 14 | 19 | 24 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// `YYYYMMDD`, as Unix seconds at the start of that day in UTC.
fn date(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().unwrap_or(0);
    let (y, m, d) = (n(0..4), n(4..6), n(6..8));
    let ok = (1990..=2200).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d);
    ok.then(|| crate::ui::fmt::days_from_civil(y, m, d) * 86_400)
}

/// A file or folder on a drive in this PC that is there.
fn there(path: &Path, folder: bool) -> bool {
    is_awake(path)
        && path
            .to_str()
            .is_some_and(|p| open::look(p).is_ok_and(|m| m.is_dir() == folder))
}

/// The path in a value, without quotes and with its variables put in.
fn path_in(value: &str, env: &Env) -> PathBuf {
    let value = value.trim().trim_matches('"').trim();
    env.expand(value).unwrap_or_default().into()
}

/// `DisplayIcon` is a file, often with `,number` behind it.
fn icon_file(value: &str, env: &Env) -> Option<PathBuf> {
    let value = match value.rsplit_once(',') {
        Some((file, n)) if n.trim().parse::<i32>().is_ok() => file,
        _ => value,
    };
    Some(path_in(value, env)).filter(|p| there(p, false))
}

/// The first that is there of: what the entry names, where its icon's program is, where its
/// uninstaller is.
fn folder_of(location: &str, icon: Option<&Path>, command: &str, env: &Env) -> Option<PathBuf> {
    let named = Some(path_in(location, env)).filter(|p| usual(p));
    let of_icon = icon
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
        .and_then(Path::parent);
    let uninstaller = env.expand(command).and_then(|c| file_of(&c));
    let of_uninstaller = uninstaller.as_deref().and_then(Path::parent);
    let others = [of_icon, of_uninstaller];
    let others = others
        .into_iter()
        .flatten()
        .filter(|p| usual(p) && !passing(p));
    let others: Vec<PathBuf> = others.map(Path::to_path_buf).collect();
    named.into_iter().chain(others).find(|p| there(p, true))
}

/// Whether this can be an app's own folder: no drive, not Windows, and no folder that many share.
fn usual(path: &Path) -> bool {
    let text = lower(path);
    let var = |name| std::env::var_os(name).map(|v| lower(Path::new(&v)));
    let windows = var("SystemRoot").is_some_and(|w| under(&text, &w));
    let shared = [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
    ];
    let shared = shared.into_iter().filter_map(var).any(|s| s == text);
    let programs = var("LOCALAPPDATA").is_some_and(|l| text == format!(r"{l}\programs"));
    text.len() > 3 && !windows && !shared && !programs
}

/// Where installers keep copies of themselves: not where the app is.
fn passing(path: &Path) -> bool {
    let text = lower(path);
    let parts = [
        r"\temp",
        r"\package cache",
        r"\installshield installation information", // lang: no
    ];
    parts
        .iter()
        .any(|p| text.ends_with(p) || text.contains(&format!(r"{p}\")))
}

/// In lower case, without a `\` at the end.
fn lower(path: &Path) -> String {
    let text = path.to_string_lossy().to_lowercase();
    text.trim_end_matches('\\').to_string()
}

/// `path` is `folder` or in it. Both as `lower` gives them.
fn under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Fills `last_used` from what was seen running under each app's folder.
pub fn last_used(apps: &mut [App], shared: &Shared) {
    let seen: Vec<(String, i64)> = {
        let known = shared.apps.lock().unwrap_or_else(PoisonError::into_inner);
        let ids = known.all().into_iter().filter_map(|(id, _)| known.meta(id));
        ids.filter(|m| m.last_seen > 0)
            .map(|m| (lower(Path::new(&m.path)), m.last_seen))
            .collect()
    };
    newest(apps, &seen);
}

fn newest(apps: &mut [App], seen: &[(String, i64)]) {
    for app in apps {
        let Some(folder) = app.folder.as_deref().map(lower) else {
            continue;
        };
        let in_it = seen.iter().filter(|(path, _)| under(path, &folder));
        app.last_used = in_it.map(|s| s.1).max();
    }
}

/// Those from the Store. Slow, so shown later than the others.
pub fn store(desk: &Desk) -> Result<Vec<App>, String> {
    let plain = |e: windows::core::Error| e.message();
    // Empty stands for our own user, which needs no administrator rights.
    let own = single::user_sid().is_ok_and(|s| s == desk.sid);
    let sid = HSTRING::from(if own { "" } else { desk.sid.as_str() });
    let manager = super::guard::packages().map_err(plain)?;
    let packages = manager.FindPackagesByUserSecurityId(&sid).map_err(plain)?;
    Ok(packages
        .into_iter()
        .take(MOST)
        .filter_map(packaged)
        .collect())
}

/// `None`: not an app of its own, part of Windows, or without a name.
fn packaged(p: Package) -> Option<App> {
    if p.IsFramework().ok()?
        || p.IsResourcePackage().ok()?
        || p.SignatureKind().ok()? == PackageSignatureKind::System
    {
        return None;
    }
    let text = |t: windows::core::Result<HSTRING>| {
        clean(&t.map(|t| t.to_string_lossy()).unwrap_or_default(), NAME)
    };
    let name = text(p.DisplayName());
    if name.is_empty() || name.starts_with("ms-resource:") {
        return None;
    }
    let id = p.Id().ok()?;
    let full = id.FullName().ok()?.to_string_lossy();
    let version = id
        .Version()
        .ok()
        .map(|v| format!("{}.{}.{}.{}", v.Major, v.Minor, v.Build, v.Revision));
    // Ticks of 100 ns since 1601.
    let date = p
        .InstalledDate()
        .ok()
        .map(|d| d.universal_time / 10_000_000 - 11_644_473_600);
    let folder = p
        .InstalledPath()
        .ok()
        .map(|f| PathBuf::from(f.to_os_string()));
    Some(App {
        id: super::id(Origin::Store, &full),
        origin: Origin::Store,
        name,
        publisher: text(p.PublisherDisplayName()),
        version: version.unwrap_or_default(),
        size: None,
        date: date.filter(|&d| d > 0),
        last_used: None,
        icon: None,
        folder: folder.filter(|f| there(f, true)),
        named: true,
        how: How::Package(full),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uninstall::remove::tests::{make_junction, Dir};

    fn raw(name: &str, command: &str) -> Raw {
        Raw {
            name: name.into(),
            uninstall: command.into(),
            ..Raw::default()
        }
    }

    // As an entry of the machine has it.
    fn app(origin: Origin, key: &str, raw: Raw) -> Option<App> {
        super::app(origin, key, raw, &Env::machine())
    }

    fn how(command: &str) -> How {
        super::how(command, &Env::machine())
    }

    fn icon_file(value: &str) -> Option<PathBuf> {
        super::icon_file(value, &Env::machine())
    }

    fn folder_of(location: &str, icon: Option<&Path>, command: &str) -> Option<PathBuf> {
        super::folder_of(location, icon, command, &Env::machine())
    }

    fn of(r: Raw) -> Option<App> {
        app(Origin::Machine, "Key", r)
    }

    #[test]
    fn hidden_entries() {
        assert!(of(raw("", "a")).is_none());
        let hidden = [
            Raw {
                system: true,
                ..raw("a", "a")
            },
            Raw {
                parent: true,
                ..raw("a", "a")
            },
            Raw {
                release: "Security Update".into(),
                ..raw("a", "a")
            },
            Raw {
                release: "Hotfix".into(),
                ..raw("a", "a")
            },
        ];
        assert!(hidden.into_iter().all(|r| of(r).is_none()));
        assert!(app(Origin::Machine, "KB123456", raw("a", "a")).is_none());
        assert!(app(Origin::Machine, "KBoard", raw("a", "a")).is_some());
        let ours = crate::setup::ENTRY.rsplit('\\').next().unwrap();
        assert!(app(Origin::Machine, ours, raw("a", "a")).is_none());
    }

    #[test]
    fn how_it_goes() {
        let guid = "{01234567-89AB-CDEF-0123-456789abcdef}";
        let msi = |key| {
            app(
                Origin::Machine,
                key,
                Raw {
                    msi: true,
                    ..raw("a", "")
                },
            )
        };
        assert_eq!(msi(guid).unwrap().how, How::Msi(guid.into()));
        assert_eq!(msi("{0123}").unwrap().how, How::Refused(NO_COMMAND));
        let no = Raw {
            no_remove: true,
            ..raw("a", "x")
        };
        assert_eq!(of(no).unwrap().how, How::Refused(NO_REMOVE));

        let me = std::env::current_exe().unwrap();
        let here = format!("\"{}\" /x", me.display());
        assert_eq!(how(&here), How::Command(here.clone()));
        assert_eq!(how("msiexec /x {1}"), How::Command("msiexec /x {1}".into()));
        let gone = format!("\"{}.gone.exe\" /x", me.display());
        assert_eq!(how(&gone), How::Missing);
        for net in [
            r"\\pc\share\u.exe",
            "\"\\\\pc\\share\\u.exe\"",
            "//pc/u.exe",
        ] {
            assert_eq!(how(net), How::Refused(NETWORK), "{net}");
        }
        // Not to be looked for, so not said to be gone.
        for unsure in [
            r"%NOT_SET_HERE%\u.exe",
            r"%LOCALAPPDATA%\u.exe", // of whom, in an entry of the machine?
            r"?:\u.exe",
            "?:/u.exe",
            // Windows looks for these itself.
            "winget uninstall Foo.Bar",
            "none-such.exe /x",
            r"powershell -File C:\none\u.ps1",
            r"C:\none\u.ps1 /x",
        ] {
            assert_eq!(how(unsure), How::Command(unsure.into()), "{unsure}");
        }
        // Behind a link to a drive that is away.
        let dir = Dir::new("list-how");
        let away = dir.folder("away");
        make_junction(&dir.folder("link"), &away).unwrap();
        std::fs::remove_dir(&away).unwrap();
        let behind = dir.0.join(r"link\u.exe").display().to_string();
        for unsure in [format!("\"{behind}\" /x"), format!("{behind} /x")] {
            assert_eq!(how(&unsure), How::Command(unsure.clone()), "{unsure}");
        }
        let gone = format!("{} /x", dir.0.join(r"none\u.exe").display());
        assert_eq!(how(&gone), How::Missing);
        assert_eq!(how(&"x".repeat(COMMAND + 1)), How::Refused(TOO_LONG));
        // The quiet command only if there is no other.
        let quiet = Raw {
            quiet: here.clone(),
            ..raw("a", "")
        };
        assert_eq!(of(quiet).unwrap().how, How::Command(here));
    }

    #[test]
    fn facts_are_cleaned_and_checked() {
        let r = Raw {
            publisher: "A\u{202E}B\r\n C".into(),
            size_kb: Some(2),
            date: "20260131".into(),
            ..raw(&format!("  N{}", "n".repeat(500)), "x")
        };
        let a = of(r).unwrap();
        assert_eq!((a.publisher.as_str(), a.size), ("AB C", Some(2048)));
        assert_eq!(a.name.chars().count(), NAME);
        assert_eq!(a.date, Some(1_769_817_600));
        for bad in ["", "2026", "20261301", "20260100", "2026013x", "+2026013"] {
            assert_eq!(date(bad), None, "{bad}");
        }
    }

    #[test]
    fn folder_and_icon() {
        let me = std::env::current_exe().unwrap();
        let dir = me.parent().unwrap().to_path_buf();
        let icon = icon_file(&format!("\"{}\",-3", me.display()));
        assert_eq!(icon.as_deref(), Some(me.as_path()));
        assert_eq!(icon_file(r"\\pc\share\a.ico,0"), None);
        let named = format!("\"{}\\\"", dir.display());
        assert!(folder_of(&named, None, "").is_some());
        assert_eq!(folder_of("", icon.as_deref(), ""), Some(dir.clone()));
        assert_eq!(
            folder_of("", None, &format!("\"{}\"", me.display())),
            Some(dir.clone())
        );
        let pf = std::env::var("ProgramFiles").unwrap();
        for shared in [r"C:\", r"C:\Windows\System32", &pf, r"\\pc\share\app"] {
            assert_eq!(folder_of(shared, None, ""), None, "{shared}");
        }
        let of = |location: &str| {
            let r = Raw {
                location: location.into(),
                icon: me.display().to_string(),
                ..raw("a", "x")
            };
            of(r).map(|a| (a.folder, a.named)).unwrap()
        };
        assert_eq!(of(&named), (Some(dir.clone()), true));
        assert_eq!(of(""), (Some(dir.clone()), false));
        assert_eq!(of(&format!(r"{}\none", dir.display())), (Some(dir), false));
        assert!(passing(Path::new(r"C:\x\Temp\y")) && !passing(Path::new(r"C:\x\Tempo")));
    }

    #[test]
    fn newest_use_under_the_folder() {
        let mut apps = [of(raw("a", "x")).unwrap()];
        apps[0].folder = Some(r"D:\Apps\Foo".into());
        let seen = [
            (r"d:\apps\foo\a.exe".to_string(), 5),
            (r"d:\apps\foo\b\c.exe".to_string(), 9),
            (r"d:\apps\foobar\a.exe".to_string(), 20),
        ];
        newest(&mut apps, &seen);
        assert_eq!(apps[0].last_used, Some(9));
    }

    /// Only reads. Says how many, and how long: never which.
    #[test]
    #[ignore = "reads the apps of this PC: run by hand"]
    fn pc_time_of_the_list() {
        let desk = Desk {
            sid: single::user_sid().unwrap(),
            donors: Vec::new(),
        };
        let start = std::time::Instant::now();
        let found = registry(&desk).unwrap();
        println!("registry: {} in {:?}", found.len(), start.elapsed());
        let start = std::time::Instant::now();
        let found = store(&desk).unwrap();
        println!("store: {} in {:?}", found.len(), start.elapsed());
    }
}
