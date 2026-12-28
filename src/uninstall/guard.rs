//! What is never offered and never removed. Every rule says no when it is not sure.

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use windows::core::{GUID, HSTRING, PWSTR};
use windows::Management::Deployment::PackageManager;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    ERROR_UNSUPPORTED_TYPE, HANDLE, STATUS_INVALID_CID, UNICODE_STRING,
};
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};
use windows::Win32::System::Com::{CoIncrementMTAUsage, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartMenu, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_PublicDesktop, FOLDERID_RoamingAppData, FOLDERID_SavedGames, FOLDERID_SkyDrive,
    FOLDERID_StartMenu, FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY,
};

use super::command::{all_gone_or, folders, programs, Env};
use super::keys::{self, below};
use super::run::Desk;
use super::{App, Hive, How, Origin, What, ENTRIES, ENTRIES_32};
use crate::lang;
use crate::reg::{self, Root};
use crate::sample::nt::Snapshot;
use crate::single::{lower, real_path, same_path};
use crate::system::services::{self, Care, Run};
use crate::system::startup::{self, Com};
use crate::{apps, control, place, setup};

// Told apart by their English, and shown by `lang::get`.
const UNREAD: &str = n!("Not everything on this PC could be read");
const PLAIN: &str = n!("It is not a plain path");
const GONE: &str = n!("It is not there any more");
const DRIVE: &str = n!("It is not on a drive of this PC");
const LINK: &str = n!("It is, or is in, a link or a synchronised folder");
const SHARED: &str = n!("It is not a folder of only one app");
const WINDOWS: &str = n!("It can belong to Windows");
const OURS: &str = n!("Task Control needs it");
const YOURS: &str = n!("Your own files can be in it");
const OTHER: &str = n!("Another app uses it");
const USED: &str = n!("A running program or a service uses it");
const RIGHTS: &str = n!("It is for all users, but the app was only for one");
const NOT_SAFE: &str = n!("It could not be told whose it is");

/// A folder in which leftovers are looked for. It is never one itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    ProgramFiles,
    ProgramFiles32,
    ProgramData,
    Local,
    /// `Local\Programs`.
    LocalPrograms,
    /// `Local\Packages`: only the family of the removed package.
    Packages,
    Roaming,
    LocalLow,
    /// `Local\Temp`.
    Temp,
    /// `Local\CrashDumps`.
    CrashDumps,
    /// Start menus and desktops: only `.lnk`.
    CommonMenu,
    CommonDesktop,
    Menu,
    Desktop,
}

impl Place {
    fn only_links(self) -> bool {
        use Place::*;
        matches!(self, CommonMenu | CommonDesktop | Menu | Desktop)
    }
}

/// What has to be known to tell whether something may go. A part that could not be read forbids
/// everything.
#[derive(Clone, Default, Debug)]
pub struct World {
    /// The places that are there, by their real paths.
    pub places: Vec<(Place, PathBuf)>,
    /// Names of all other apps that are installed, as their entries give them.
    pub names: Vec<String>,
    /// The parts that could not be read.
    pub unread: Vec<String>,
    /// Everything was tried, so that an empty `World` allows nothing.
    pub(super) complete: bool,
    /// The user whose hive and places these are.
    pub(super) sid: String,
    pub(super) windows: Vec<PathBuf>,
    pub(super) ours: Vec<PathBuf>,
    /// Folders with files of users.
    pub(super) yours: Vec<PathBuf>,
    /// Folders of the other apps.
    pub(super) others: Vec<PathBuf>,
    /// Files of running programs and of services.
    pub(super) busy: Vec<PathBuf>,
    pub(super) named: Vec<Named>,
    /// Makers of the other apps, folded.
    pub(super) makers: Vec<String>,
    /// The app that goes: what its entry says.
    pub(super) machine: bool,
    pub(super) folder: Option<PathBuf>,
    pub(super) entry: Option<(Hive, String)>,
    /// Its icon or its uninstaller is in that folder: it is more than a claim.
    pub(super) proven: bool,
    /// Windows Installer keeps a list of its own, which its entry has to match.
    pub(super) msi: bool,
    /// The folder of the desktop user, `C:\Users\name`.
    pub(super) profile: Option<PathBuf>,
    pub(super) product: String,
    pub(super) own: Named,
    pub(super) maker: Vec<String>,
    /// Of a removed Store app that no other package of it needs.
    pub(super) family: Option<String>,
    /// What `%NAMES%` mean in entries of the machine and of the desktop user.
    pub(super) env: Env,
    pub(super) user_env: Env,
}

type Yes = Result<(), &'static str>;

/// Letters and digits in lower case, for comparing names.
pub fn fold(name: &str) -> String {
    let all = name.chars().filter(|c| c.is_alphanumeric());
    all.flat_map(char::to_lowercase).collect()
}

/// The name of an app without its version and what follows that, folded.
fn product(name: &str) -> String {
    let version = |word: &&str| {
        let word = word.trim_start_matches(['(', 'v', 'V']);
        !word.starts_with(|c: char| c.is_ascii_digit()) && !word.is_empty()
    };
    let mut words = name.split_whitespace();
    let first = words.next().unwrap_or_default().to_string();
    fold(&words.take_while(version).fold(first, |a, b| a + b))
}

/// How another app, or the one that goes, can be called on disk and in the registry.
#[derive(Clone, Default, Debug)]
pub(super) struct Named {
    makers: Vec<String>,
    /// The words of its name before a version or a bracket, folded.
    words: Vec<String>,
    /// The same without the maker's words at the start: "Chrome" of "Google Chrome".
    short: Vec<String>,
    /// With the maker, for `Google\Chrome`, and without.
    full: Vec<String>,
    bare: Vec<String>,
}

impl Named {
    pub fn new(name: &str, publisher: &str) -> Named {
        let plain = name.split('(').next().unwrap_or_default();
        let plain = if fold(plain).is_empty() { name } else { plain };
        let all: Vec<&str> = plain
            .split_whitespace()
            .filter(|w| !fold(w).is_empty())
            .collect();
        let version = |word: &str| {
            let word = word.trim_start_matches(['v', 'V']);
            word.is_empty() || word.starts_with(|c: char| c.is_ascii_digit())
        };
        let end = all.iter().skip(1).position(|w| version(w));
        let end = end.map_or(all.len(), |at| at + 1);
        let all: Vec<String> = all.into_iter().map(fold).collect();
        let maker: Vec<String> = publisher.split_whitespace().map(fold).collect();
        // Not all of it: a maker can have an app of its own name.
        let start = all[..end].iter().take(end.saturating_sub(1));
        let start = start.take_while(|w| maker.contains(w)).count();
        let mut named = Named {
            makers: makers(publisher),
            words: all[..end].to_vec(),
            short: all[start..end].to_vec(),
            full: vec![fold(name), product(name), all.concat(), all[..end].concat()],
            bare: vec![all[start..].concat(), all[start..end].concat()],
        };
        for list in [&mut named.full, &mut named.bare] {
            list.retain(|n| !n.is_empty());
        }
        named
    }

    /// `other` is this app too: beside it for another user, in another version, or in another
    /// edition ("Mozilla Firefox ESR"). They share their data, whatever that is called.
    pub fn is_also(&self, other: &Named) -> bool {
        let makers = self.makers.iter().any(|m| other.makers.contains(m));
        !self.words.is_empty()
            && (self.words == other.words || makers && other.short.starts_with(&self.short))
    }
}

/// The names under which a maker may have folders and keys, folded: all of it without its legal
/// form, and its first word.
fn makers(publisher: &str) -> Vec<String> {
    const FORMS: [&str; 14] = [
        "inc",
        "ltd",
        "limited",
        "gmbh",
        "llc",
        "corporation",
        "corp",
        "co",
        "ab",
        "ag",
        "sa",
        "bv",
        "oy",
        "kg",
    ];
    let words: Vec<String> = publisher.split_whitespace().map(fold).collect();
    let end = words
        .iter()
        .rposition(|w| !w.is_empty() && !FORMS.contains(&w.as_str()));
    let words = &words[..end.map_or(0, |i| i + 1)];
    let mut names = vec![words.concat()];
    names.extend(words.first().cloned());
    names.retain(|n| !n.is_empty());
    names.dedup();
    names
}

/// `path` is `dir` or in it.
fn inside(path: &Path, dir: &Path) -> bool {
    lower(path).starts_with(lower(dir))
}

/// One is the other, or in it.
fn touches(a: &Path, b: &Path) -> bool {
    inside(a, b) || inside(b, a)
}

/// `X:\...` with names that mean the same to every function of Windows.
pub(super) fn is_plain(path: &Path) -> bool {
    const DEVICES: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];
    let Some(text) = path.to_str() else {
        return false; // half a character
    };
    let bytes = text.as_bytes();
    if !matches!(*bytes, [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()) {
        return false;
    }
    let rest = &text[3..];
    rest.is_empty()
        || rest.split('\\').all(|name| {
            let odd = |c: char| c.is_control() || "<>:\"/|?*".contains(c);
            let stem = name.split('.').next().unwrap_or_default().trim_end();
            let stem = stem.to_lowercase();
            let port = stem.strip_prefix("com").or(stem.strip_prefix("lpt"));
            let device = DEVICES.contains(&stem.as_str())
                || port
                    .is_some_and(|n| n.chars().count() == 1 && !n.starts_with(char::is_alphabetic));
            // `Name.{ID}` is something else than a folder for the shell.
            !name.is_empty()
                && !name.contains(".{")
                && !name.ends_with(['.', ' '])
                && !name.contains(odd)
                && !device
        })
}

fn on_fixed_drive(path: &Path) -> bool {
    let root = HSTRING::from(&path.to_string_lossy()[..3]);
    // SAFETY: plain call. 3: DRIVE_FIXED.
    unsafe { GetDriveTypeW(&root) == 3 }
}

/// Where the file or folder is, by the name that Windows gives it. Of a link: the link.
fn where_is(path: &Path) -> std::io::Result<PathBuf> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(7)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    real_path(HANDLE(file.as_raw_handle())).ok_or(ErrorKind::Other.into())
}

/// A path with every link on it followed, or as it is if nothing is there.
fn followed(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).ok();
    let real = real.and_then(|r| Some(PathBuf::from(r.to_str()?.strip_prefix(r"\\?\")?)));
    real.unwrap_or_else(|| path.into())
}

/// Link, placeholder of a file in the internet, or kept on this PC by such a program. Windows hides
/// the first mark of placeholders from programs, so the others count too.
fn is_link(attributes: u32) -> bool {
    const MARKS: u32 = 0x400 // reparse point
        | 0x1000 // offline
        | 0x4_0000 // recall on open
        | 0x8_0000 // pinned
        | 0x10_0000 // unpinned
        | 0x40_0000; // recall on data access
    attributes & MARKS != 0
}

/// Names that Windows, or what comes with it, has in the places. Also what is in them.
fn of_windows(name: &str) -> bool {
    // lang: no
    const NAMES: [&str; 22] = [
        "common files",
        "windowsapps",
        "modifiablewindowsapps",
        "internet explorer",
        "dotnet",
        "msbuild",
        "reference assemblies",
        "package cache",
        "packages",
        "installshield installation information",
        "uninstall information",
        "ssh",
        "virtualstore",
        "windows",
        "windowspowershell",
        "inetpub",
        "msocache",
        "perflogs",
        "system volume information",
        "recovery",
        "boot",
        "efi",
    ];
    let name = name.to_lowercase();
    // Also `$Recycle.Bin`, `$WinREAgent` and `Windows.old`.
    let starts = ["microsoft", "windows ", "windows.", "uso", "regid.", "$"];
    NAMES.contains(&name.as_str()) || starts.iter().any(|s| name.starts_with(s))
}

/// Folders for many apps, by their names. An entry that names one means what is in it.
fn is_common(name: &str) -> bool {
    // lang: no
    const NAMES: [&str; 27] = [
        "app",
        "apps",
        "applications",
        "backup",
        "bin",
        "common",
        "data",
        "desktop",
        "documents",
        "downloads",
        "drivers",
        "games",
        "home",
        "install",
        "installs",
        "program files",
        "program files (x86)",
        "programdata",
        "programme",
        "programs",
        "software",
        "steamapps",
        "steamlibrary",
        "temp",
        "tmp",
        "tools",
        "users",
    ];
    NAMES.contains(&name.to_lowercase().as_str())
}

/// Surely not there: the drive is, and says so.
pub(super) fn is_gone(path: &Path) -> bool {
    is_plain(path)
        && on_fixed_drive(path)
        && fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
        // What is there above it says no, and is no link to a drive that may be away.
        && path
            .ancestors()
            .skip(1)
            .find_map(|above| fs::symlink_metadata(above).ok().map(|m| (above, m)))
            .is_some_and(|(above, m)| above.parent().is_none() || m.file_attributes() & 0x400 == 0)
}

/// Whether more than the icon or the uninstaller, which lie in it, says that the folder is the app's:
/// the entry, or its own name.
pub(super) fn is_claimed(app: &App, folder: &Path) -> bool {
    let own = Named::new(&app.name, &app.publisher);
    let name = folder.file_name().map(|n| fold(&n.to_string_lossy()));
    let is = |n: &String| {
        [&own.full, &own.bare, &own.makers]
            .iter()
            .any(|l| l.contains(n))
    };
    app.named || name.is_some_and(|n| is(&n))
}

/// Whether the uninstaller of an app is surely gone. `env`: of the owner of the entry.
pub(super) fn uninstaller_gone(how: &How, env: &Env) -> bool {
    match how {
        How::Missing => true,
        How::Command(command) => env
            .expand(command)
            .is_some_and(|c| all_gone_or(&c, &|_| false)),
        _ => false,
    }
}

impl World {
    /// Reads this PC. `app`: the one that goes, which alone does not protect its own folder.
    pub fn read(desk: &Desk, app: &App) -> World {
        let machine = Env::machine();
        let (user, failed) = match Env::user(desk) {
            Ok(env) => (env, None),
            Err(why) => (Env::default(), Some(why)),
        };
        let mut w = World::of(app, &desk.sid, machine, user);
        w.unread.extend(failed);
        type Read = fn(&mut World, &Desk, &App) -> Done;
        let parts: [(&str, Read); 6] = [
            (n!("Folders of the user"), World::read_folders),
            (n!("User accounts"), World::read_users),
            (n!("Synchronised folders"), World::read_clouds),
            (n!("Installed apps"), World::read_entries),
            (n!("Store apps"), World::read_packages),
            (n!("Running programs and services"), World::read_busy),
        ];
        for (name, read) in parts {
            if let Err(why) = read(&mut w, desk, app) {
                w.unread.push(format!("{}: {why}", lang::get(name)));
            }
        }
        let windows = PathBuf::from(apps::windows_dir());
        if windows.as_os_str().is_empty() {
            w.unread.push("Windows".into()); // lang: no
        }
        w.windows = vec![windows];
        // Wherever the data is, was, or is about to be.
        w.ours = place::all();
        w.ours.extend(place::given());
        w.ours.push(setup::DIR.into());
        let exe = std::env::current_exe().ok();
        w.ours
            .extend(exe.and_then(|e| Some(e.parent()?.to_path_buf())));
        w.finish();
        w
    }

    fn of(app: &App, sid: &str, env: Env, user_env: Env) -> World {
        let maker = makers(&app.publisher);
        let machine = matches!(app.origin, Origin::Machine | Origin::Machine32);
        let theirs = if machine { &env } else { &user_env };
        let uninstaller = match &app.how {
            How::Command(command) => programs(&theirs.expand(command).unwrap_or_default()),
            _ => Vec::new(),
        };
        World {
            proven: app.folder.as_ref().is_some_and(|folder| {
                let icon = app.icon.as_ref().is_some_and(|f| inside(f, folder));
                (icon || all_inside(&uninstaller, folder)) && is_claimed(app, folder)
            }),
            msi: matches!(app.how, How::Msi(_)),
            sid: sid.into(),
            machine,
            folder: app.folder.clone(),
            entry: app.entry(sid),
            product: product(&app.name),
            own: Named::new(&app.name, &app.publisher),
            maker,
            env,
            user_env,
            ..World::default()
        }
    }

    /// Adds the real path of everything that is protected, and marks the end.
    fn finish(&mut self) {
        for list in [
            &mut self.windows,
            &mut self.ours,
            &mut self.yours,
            &mut self.others,
            &mut self.busy,
        ] {
            list.retain(|p| !p.as_os_str().is_empty());
            let real: Vec<_> = list.iter().map(|p| followed(p)).collect();
            list.extend(real);
            list.sort();
            list.dedup();
        }
        // An entry that names a whole place, or a drive, says nothing about its own app.
        let places: Vec<_> = self.places.iter().map(|(_, p)| p.clone()).collect();
        self.others
            .retain(|o| o.parent().is_some() && !places.iter().any(|p| inside(p, o)));
        self.complete = self.unread.is_empty();
    }

    /// Whether this file or folder may be offered and removed. Else why not.
    pub fn may_offer(&self, path: &Path) -> Yes {
        if !self.complete {
            return Err(UNREAD);
        }
        if !is_plain(path) {
            return Err(PLAIN);
        }
        if path.parent().is_none() {
            return Err(SHARED); // a drive
        }
        if !on_fixed_drive(path) {
            return Err(DRIVE);
        }
        for part in path.ancestors() {
            match fs::symlink_metadata(part) {
                // The mark of a drive means nothing.
                Ok(m) if part.parent().is_some() && is_link(m.file_attributes()) => {
                    return Err(LINK)
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => return Err(GONE),
                Err(_) => return Err(NOT_SAFE),
            }
        }
        if !where_is(path).is_ok_and(|real| same_path(&real, path)) {
            return Err(PLAIN);
        }

        let own = self.folder.as_ref().is_some_and(|f| same_path(f, path));
        self.belongs(path, own)?;
        let any = |list: &[PathBuf]| list.iter().any(|p| touches(path, p));
        if any(&self.windows) {
            return Err(WINDOWS);
        }
        if any(&self.ours) {
            return Err(OURS);
        }
        if any(&self.others) {
            return Err(OTHER);
        }
        if self.busy.iter().any(|p| inside(p, path)) {
            return Err(USED);
        }
        Ok(())
    }

    /// The rules about places and names, and about files of users.
    fn belongs(&self, path: &Path, own: bool) -> Yes {
        if self.places.iter().any(|(_, p)| inside(p, path)) {
            return Err(SHARED);
        }
        let place = self.places.iter().filter(|(_, p)| inside(path, p));
        let place = place.max_by_key(|(_, p)| p.components().count());
        let yours = self.yours.iter().any(|p| touches(path, p));
        let Some((place, root)) = place else {
            // Somewhere else only what the entry names, and nothing that holds more than one app.
            let names = names_below(path, Path::new(&path.to_string_lossy()[..3]));
            return match () {
                _ if yours => Err(YOURS),
                _ if !own => Err(SHARED),
                _ if names.iter().any(|n| of_windows(n)) => Err(WINDOWS),
                _ if names.last().is_none_or(|n| is_common(n)) => Err(SHARED),
                _ => Ok(()),
            };
        };
        if place.only_links() {
            let link = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
            return if link && fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
                Ok(())
            } else {
                Err(YOURS)
            };
        }
        if yours {
            return Err(YOURS);
        }
        let names = names_below(path, root);
        if *place == Place::Packages {
            let family = self.family.as_ref().filter(|_| names.len() == 1);
            let same = family.is_some_and(|f| f.to_lowercase() == names[0].to_lowercase());
            return if same { Ok(()) } else { Err(OTHER) };
        }
        if names.iter().any(|n| of_windows(n)) {
            return Err(WINDOWS);
        }
        if !self.machine && matches!(place, Place::ProgramFiles | Place::ProgramFiles32) {
            return Err(RIGHTS);
        }
        let empty = || fs::read_dir(path).is_ok_and(|mut all| all.next().is_none());
        self.names_allow(&names, own, &empty)
    }

    /// Whether the app is installed another time, for example in another version.
    pub(super) fn is_twice(&self) -> bool {
        self.named.iter().any(|other| self.own.is_also(other))
    }

    /// Whether the last of these names is that of another app, alone or behind its maker's.
    fn is_of_others(&self, names: &[String]) -> bool {
        let Some(last) = names.last().map(|n| fold(n)) else {
            return false;
        };
        let above = names.len().checked_sub(2).map(|i| fold(&names[i]));
        let joined = above.as_ref().map(|a| format!("{a}{last}"));
        // The rules for a maker's folder are others.
        let maker = above.is_none() && self.maker.contains(&last);
        let ours = above.is_some_and(|a| self.maker.contains(&a));
        self.named.iter().any(|o| {
            // "Reader" in the folder of our maker is not the reader of another one.
            let foreign = ours && !o.makers.iter().any(|m| self.maker.contains(m));
            (o.full.contains(&last) && !maker)
                || joined.as_ref().is_some_and(|j| o.full.contains(j))
                || (o.bare.contains(&last) && !foreign && !maker)
        })
    }

    /// The rules about names, for folders and keys. `names`: those below the place.
    fn names_allow(&self, names: &[String], own: bool, empty: &dyn Fn() -> bool) -> Yes {
        let last = fold(names.last().ok_or(SHARED)?);
        // What an app has beside its own folder is shared with every other one of that name.
        if !own && (self.is_twice() || (1..=names.len()).any(|n| self.is_of_others(&names[..n]))) {
            return Err(OTHER);
        }
        if names.len() == 1 {
            if self.makers.contains(&last) {
                return Err(OTHER);
            }
            // All that this maker has. Its only app can have the same name.
            if !own && self.maker.contains(&last) && last != self.product && !empty() {
                return Err(SHARED);
            }
        }
        Ok(())
    }

    /// The same for a registry key with everything in it.
    pub fn may_offer_key(&self, hive: &Hive, key: &str) -> Yes {
        if !self.complete {
            return Err(UNREAD);
        }
        if !keys::is_plain(key) {
            return Err(PLAIN);
        }
        let rest = match hive {
            Hive::Machine if !self.machine => return Err(RIGHTS),
            Hive::Machine => below(key, r"SOFTWARE\WOW6432Node").or(below(key, "SOFTWARE")),
            Hive::User(sid) if *sid != self.sid => return Err(YOURS),
            Hive::User(_) => below(key, r"Software\WOW6432Node").or(below(key, "Software")), // lang: no
        };
        let names: Vec<String> = match rest {
            Some(rest) if !rest.is_empty() => rest.split('\\').map(Into::into).collect(),
            _ => return Err(SHARED),
        };
        if names.len() > 2 {
            return Err(SHARED);
        }
        const NAMES: [&str; 9] = [
            "classes",
            "policies",
            "wow6432node",
            "clients",
            "registeredapplications",
            "odbc",
            "openssh",
            "khronos",
            "appdatalow",
        ];
        let known = |n: &String| NAMES.contains(&n.to_lowercase().as_str()) || of_windows(n);
        if names.iter().any(known) {
            return Err(WINDOWS);
        }
        let inside = keys::inside(hive, key).map_err(|_| LINK)?;
        let empty = || inside.is_empty();
        self.names_allow(&names, false, &empty)?;
        // A maker's key, whoever that is, with a key of another app.
        let other = |n: &String| self.is_of_others(&[&names[..], std::slice::from_ref(n)].concat());
        if inside.iter().any(other) {
            return Err(OTHER);
        }
        match keys::read(hive, key) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(GONE),
            Err(_) => Err(LINK),
        }
    }

    /// The same for everything a find can be: also the entries that start a program, if that is
    /// gone or in the folder of the app.
    pub fn may_remove(&self, what: &What) -> Yes {
        match what {
            What::Folder(path) => match fs::symlink_metadata(path) {
                Ok(m) if !m.is_dir() => Err(NOT_SAFE),
                _ => self.may_offer(path),
            },
            What::File(path) => match fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() => Err(NOT_SAFE),
                _ => self.may_offer(path).and_then(|()| self.link_ours(path)),
            },
            What::Key(hive, key) => self.may_remove_key(hive, key),
            What::Value(hive, key, name) => {
                self.may_change(hive)?;
                let keys = [
                    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run",
                    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
                ];
                if !keys.iter().any(|k| k.eq_ignore_ascii_case(key)) {
                    return Err(NOT_SAFE);
                }
                let value = keys::read_value(hive, key, name).map_err(|_| NOT_SAFE)?;
                self.starts_ours(hive, value.ok_or(GONE)?)
            }
            What::Service(id) => self.may_remove_service(id),
        }
    }

    fn may_remove_key(&self, hive: &Hive, key: &str) -> Yes {
        const PATHS: [&str; 2] = [
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths",
        ];
        let same = |(h, k): &(Hive, String)| h == hive && k.to_lowercase() == key.to_lowercase();
        let entry = self.entry.as_ref().is_some_and(same);
        let program = PATHS
            .iter()
            .find_map(|p| below(key, p))
            .is_some_and(|name| !name.is_empty() && !name.contains('\\'));
        if !entry && !program {
            return self.may_offer_key(hive, key);
        }
        self.may_change(hive)?;
        keys::read(hive, key).map_err(|_| LINK)?.ok_or(GONE)?;
        if entry {
            return if self.msi { Err(WINDOWS) } else { Ok(()) };
        }
        let value = keys::read_value(hive, key, "").map_err(|_| NOT_SAFE)?;
        self.starts_ours(hive, value.ok_or(NOT_SAFE)?)
    }

    fn may_change(&self, hive: &Hive) -> Yes {
        match hive {
            _ if !self.complete => Err(UNREAD),
            Hive::Machine if !self.machine => Err(RIGHTS),
            Hive::User(sid) if *sid != self.sid => Err(YOURS),
            _ => Ok(()),
        }
    }

    /// The program in this value is gone, or in the folder of the app.
    fn starts_ours(&self, hive: &Hive, (kind, data): (u32, Vec<u8>)) -> Yes {
        let units: Vec<u16> = data
            .as_chunks()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect();
        let text = String::from_utf16(&units).map_err(|_| NOT_SAFE)?;
        let text = text.split('\0').next().unwrap_or_default();
        if !matches!(kind, 1 | 2) {
            return Err(NOT_SAFE);
        }
        let env = match hive {
            Hive::Machine => &self.env,
            Hive::User(_) => &self.user_env,
        };
        self.command_ours(&env.expand(text).ok_or(NOT_SAFE)?)
    }

    /// What a file in a menu or on a desktop leads to: the same as for an entry that starts it.
    fn link_ours(&self, path: &Path) -> Yes {
        let place = self
            .places
            .iter()
            .find(|(p, root)| p.only_links() && inside(path, root));
        let env = match place {
            None => return Ok(()),
            Some((Place::CommonMenu | Place::CommonDesktop, _)) => &self.env,
            Some(_) => &self.user_env,
        };
        let _com = Com::start();
        let command = startup::link(path).map_err(|_| NOT_SAFE)?;
        self.command_ours(&env.expand(&command).ok_or(NOT_SAFE)?)
    }

    /// Every program that the command can mean is gone or in the folder of the app.
    fn command_ours(&self, command: &str) -> Yes {
        let all = programs(command);
        let kept: Vec<_> = self.windows.iter().chain(&self.ours).collect();
        if all.is_empty() {
            return Err(NOT_SAFE);
        }
        if all.iter().any(|p| kept.iter().any(|w| inside(p, w))) {
            return Err(WINDOWS);
        }
        if all_gone_or(command, &|p| self.in_own_folder(p)) {
            Ok(())
        } else {
            Err(OTHER)
        }
    }

    fn in_own_folder(&self, file: &Path) -> bool {
        let own = |f: &PathBuf| !same_path(f, file) && inside(file, f) && self.may_offer(f).is_ok();
        self.folder.as_ref().is_some_and(own)
    }

    fn may_remove_service(&self, id: &str) -> Yes {
        self.may_change(&Hive::Machine)?;
        let all = services::list().map_err(|_| NOT_SAFE)?;
        let service = all.iter().find(|s| s.id == id).ok_or(GONE)?;
        if service.driver || matches!(service.care, Care::Never(_)) {
            return Err(WINDOWS);
        }
        if service.run != Run::Stopped {
            return Err(n!("It is still running"));
        }
        let key = keys::service_key(id).map_err(|_| NOT_SAFE)?;
        if keys::is_deleted(&Hive::Machine, &key).map_err(|_| NOT_SAFE)? {
            return Err(keys::RESTART);
        }
        let command = self.service_command(id).map_err(|_| NOT_SAFE)?;
        self.command_ours(&command.ok_or(NOT_SAFE)?)
    }

    /// Whether the entry of the app is one of the machine, so that our own rights may be used at
    /// all, and the path is not one of the user.
    pub(super) fn with_our_rights(&self, path: &Path) -> bool {
        use Place::*;
        let user = [
            Local,
            LocalPrograms,
            Packages,
            Roaming,
            LocalLow,
            Temp,
            CrashDumps,
            Menu,
            Desktop,
        ];
        let theirs = |(p, root): &(Place, PathBuf)| user.contains(p) && inside(path, root);
        let profile = self.profile.as_ref().is_some_and(|p| inside(path, p));
        self.machine && !profile && !self.places.iter().any(theirs)
    }

    // ---- Reading this PC ----

    fn read_folders(&mut self, desk: &Desk, _: &App) -> Done {
        use Place::*;
        let token = desk.token()?;
        let folder = |id: &GUID| known_folder(id, token.as_deref().copied());
        let local = folder(&FOLDERID_LocalAppData)?;
        let all = [
            (ProgramFiles, folder(&FOLDERID_ProgramFiles)?),
            (ProgramFiles32, folder(&FOLDERID_ProgramFilesX86)?),
            (ProgramData, folder(&FOLDERID_ProgramData)?),
            (LocalPrograms, local.join("Programs")), // lang: no
            (Packages, local.join("Packages")),      // lang: no
            (Temp, local.join("Temp")),              // lang: no
            (CrashDumps, local.join("CrashDumps")),
            (Local, local),
            (Roaming, folder(&FOLDERID_RoamingAppData)?),
            (LocalLow, folder(&FOLDERID_LocalAppDataLow)?),
            (CommonMenu, folder(&FOLDERID_CommonStartMenu)?),
            (CommonDesktop, folder(&FOLDERID_PublicDesktop)?),
            (Menu, folder(&FOLDERID_StartMenu)?),
            (Desktop, folder(&FOLDERID_Desktop)?),
        ];
        for (place, path) in all {
            let path = followed(&path);
            if fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                self.places.push((place, path));
            }
        }
        for id in [
            FOLDERID_Documents,
            FOLDERID_Pictures,
            FOLDERID_Music,
            FOLDERID_Videos,
            FOLDERID_Downloads,
            FOLDERID_SavedGames,
            FOLDERID_Desktop,
            FOLDERID_PublicDesktop,
        ] {
            self.yours.push(folder(&id)?);
        }
        // Not there on a PC without OneDrive.
        self.yours.extend(folder(&FOLDERID_SkyDrive).ok());
        // What is above the places is refused already; this is for a profile without any.
        let profile = folder(&FOLDERID_Profile)?;
        self.yours
            .extend(["OneDrive", "Dropbox"].map(|n| profile.join(n))); // lang: no
        self.profile = Some(followed(&profile));
        Ok(())
    }

    /// In a text of the machine, or an error that says which.
    fn expand(&self, text: &str) -> Done<String> {
        self.env.expand(text).ok_or_else(|| unknown(text))
    }

    /// How a service starts, as it is in the registry: the list of services has it cleaned and cut,
    /// for showing.
    fn service_command(&self, id: &str) -> Done<Option<String>> {
        let key = format!(r"SYSTEM\CurrentControlSet\Services\{id}");
        let command = reg::text(Root::Machine, &key, "ImagePath");
        let command = command.map_err(|e| format!("{id}: {}", e.message()))?;
        let full = |c: String| Ok(services::full(self.expand(c.trim())?.as_str()));
        command.map(full).transpose()
    }

    /// Nothing in the profile of anybody else.
    fn read_users(&mut self, desk: &Desk, _: &App) -> Done {
        const LIST: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
        let failed = |e: windows::core::Error| e.message();
        for sid in reg::subkeys(Root::Machine, LIST).map_err(failed)? {
            if sid.eq_ignore_ascii_case(&desk.sid) {
                continue;
            }
            let key = format!(r"{LIST}\{sid}");
            let path = reg::text(Root::Machine, &key, "ProfileImagePath").map_err(failed)?;
            if let Some(path) = path {
                self.yours.push(self.expand(&path)?.into());
            }
        }
        // lang: no
        for name in ["Public", "Default"] {
            let path = reg::text(Root::Machine, LIST, name).map_err(failed)?;
            if let Some(path) = path {
                self.yours.push(self.expand(&path)?.into());
            }
        }
        Ok(())
    }

    fn read_clouds(&mut self, desk: &Desk, _: &App) -> Done {
        const ROOTS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
        let failed = |e: windows::core::Error| e.message();
        for program in reg::subkeys(Root::Machine, ROOTS).map_err(failed)? {
            let key = format!(r"{ROOTS}\{program}\UserSyncRoots");
            let read = || -> windows::core::Result<Vec<Option<String>>> {
                let users = reg::values(Root::Machine, &key)?;
                let root = |user: &String| reg::text(Root::Machine, &key, user);
                users.iter().map(root).collect()
            };
            match read() {
                Err(e) if is_closed_of_another(&e, &program, &desk.sid) => {}
                roots => {
                    let roots = roots.map_err(failed)?.into_iter().flatten();
                    self.yours.extend(roots.map(PathBuf::from));
                }
            }
        }
        let accounts = format!(r"{}\Software\Microsoft\OneDrive\Accounts", desk.sid);
        for account in reg::subkeys(Root::Users, &accounts).map_err(failed)? {
            let key = format!(r"{accounts}\{account}");
            let root = reg::text(Root::Users, &key, "UserFolder").map_err(failed)?;
            self.yours.extend(root.map(PathBuf::from));
        }
        Ok(())
    }

    /// Every entry, also those that Windows does not show.
    ///
    /// shortcut: those of users who are not signed in cannot be read. Their profiles are protected;
    /// what they have elsewhere is not known.
    fn read_entries(&mut self, _: &Desk, _: &App) -> Done {
        let failed = |e: windows::core::Error| e.message();
        let mut lists = vec![
            (Root::Machine, None, ENTRIES.to_string()),
            (Root::Machine, None, ENTRIES_32.to_string()),
        ];
        for sid in reg::subkeys(Root::Users, "").map_err(failed)? {
            for list in [ENTRIES, ENTRIES_32] {
                lists.push((Root::Users, Some(sid.clone()), format!(r"{sid}\{list}")));
            }
        }
        for (root, sid, list) in lists {
            let env = match &sid {
                None => self.env.clone(),
                Some(sid) if sid.eq_ignore_ascii_case(&self.sid) => self.user_env.clone(),
                Some(sid) => self.env.other(sid),
            };
            for name in reg::subkeys(root, &list).map_err(failed)? {
                let key = format!(r"{list}\{name}");
                let own = self
                    .entry
                    .as_ref()
                    .is_some_and(|(hive, own)| match (hive, &sid) {
                        (Hive::Machine, None) => own.eq_ignore_ascii_case(&key),
                        (Hive::User(s), Some(sid)) => {
                            s.eq_ignore_ascii_case(sid)
                                && format!(r"{s}\{own}").eq_ignore_ascii_case(&key)
                        }
                        _ => false,
                    });
                if own {
                    continue;
                }
                let text = |name: &str| text_of(root, &key, name);
                for value in [
                    "InstallLocation",
                    "DisplayIcon",
                    "UninstallString",
                    "QuietUninstallString",
                    "ModifyPath",
                    "Inno Setup: App Path", // lang: no
                ] {
                    let text = text(value)?.unwrap_or_default();
                    match env.expand(&text) {
                        Some(text) => self.others.extend(folders(&text)),
                        None => self.unread.push(unknown(&text)),
                    }
                }
                let Some(name) = text("DisplayName")?.filter(|n| !n.trim().is_empty()) else {
                    continue;
                };
                self.add_name(name, &text("Publisher")?.unwrap_or_default()); // lang: no
            }
        }
        Ok(())
    }

    fn add_name(&mut self, name: String, publisher: &str) {
        self.named.push(Named::new(&name, publisher));
        self.makers.extend(makers(publisher));
        self.names.push(name);
    }

    fn read_packages(&mut self, desk: &Desk, app: &App) -> Done {
        let failed = |e: windows::core::Error| e.message();
        let manager = packages().map_err(failed)?;
        let all = if crate::single::is_elevated() {
            manager.FindPackages()
        } else {
            manager.FindPackagesByUserSecurityId(&HSTRING::from(&desk.sid))
        };
        let own = match &app.how {
            How::Package(full) => Some(full.as_str()),
            _ => None,
        };
        self.family = own.and_then(family_of);
        for package in all.map_err(failed)? {
            let id = package.Id().map_err(failed)?;
            let full = id.FullName().map_err(failed)?.to_string_lossy();
            let family = id.FamilyName().map_err(failed)?.to_string_lossy();
            if own.is_some_and(|own| own.eq_ignore_ascii_case(&full)) {
                continue;
            }
            if self
                .family
                .as_ref()
                .is_some_and(|f| f.eq_ignore_ascii_case(&family))
            {
                self.family = None;
            }
            match package.InstalledPath() {
                Ok(path) => self.others.push(path.to_string_lossy().into()),
                Err(e) if has_no_folder(&e) => {}
                Err(e) => return Err(format!("{full}: {}", e.message())),
            }
            if !package.IsFramework().unwrap_or(false) {
                let name = package.DisplayName().map(|n| n.to_string_lossy());
                // Without it the name for programs: `Maker.App`.
                let name = name.ok().filter(|n| !n.is_empty());
                let id = id.Name().map_err(failed)?.to_string_lossy();
                let name = name.unwrap_or_else(|| id.rsplit('.').next().unwrap_or_default().into());
                let maker = package.PublisherDisplayName().unwrap_or_default();
                self.named.push(Named::new(&name, &maker.to_string_lossy()));
                self.names.push(name);
            }
        }
        Ok(())
    }

    fn read_busy(&mut self, _: &Desk, _: &App) -> Done {
        let failed = |e: windows::core::Error| e.message();
        let mut snap = Snapshot::default();
        for p in snap.take().map_err(failed)? {
            let file = image_of(p.key.pid);
            self.busy
                .extend(file.map_err(|e| format!("{}: {e}", p.image))?);
        }
        for s in services::list().map_err(failed)? {
            // Without a command it is a driver of Windows, or cannot start.
            let command = self.service_command(&s.id)?.unwrap_or_default();
            let files = programs(&command);
            // One of the app itself that stands still goes with it.
            let own = |f: &PathBuf| self.proven && all_inside(&files, f);
            if s.run == Run::Stopped && self.folder.as_ref().is_some_and(own) {
                continue;
            }
            if files.is_empty() {
                self.busy
                    .push(command.trim_matches('"').replace('/', r"\").into());
            }
            self.busy.extend(files);
            if s.driver {
                continue;
            }
            // The DLL of one that runs in a shared process.
            if let Some(dll) = service_dll(&s.id)? {
                self.busy.push(services::full(&self.expand(&dll)?).into());
            }
        }
        self.busy.retain(|p| p.is_absolute());
        Ok(())
    }
}

#[cfg(test)]
impl World {
    /// Places below `base`, with nothing else on the PC.
    pub(super) fn test(base: &Path, app: &App) -> World {
        use Place::*;
        let mut w = World::of(
            app,
            &crate::single::user_sid().unwrap(),
            Env::default(),
            Env::default(),
        );
        for (place, name) in [
            (ProgramFiles, "PF"),
            (ProgramFiles32, "PF32"),
            (ProgramData, "ProgramData"),
            (Local, "Local"),
            (LocalPrograms, r"Local\Programs"),
            (Packages, r"Local\Packages"),
            (Temp, r"Local\Temp"),
            (CrashDumps, r"Local\CrashDumps"),
            (Roaming, "Roaming"),
            (LocalLow, "LocalLow"),
            (CommonMenu, r"ProgramData\Microsoft\Windows\Start Menu"),
            (CommonDesktop, r"Public\Desktop"),
            (Menu, r"Roaming\Microsoft\Windows\Start Menu"),
            (Desktop, "Desktop"),
        ] {
            fs::create_dir_all(base.join(name)).unwrap();
            w.places.push((place, base.join(name)));
        }
        for name in ["Documents", "Desktop"] {
            fs::create_dir_all(base.join(name)).unwrap();
            w.yours.push(base.join(name));
        }
        w.windows = vec![base.join("Windows")];
        w.ours = vec![
            base.join("Task Control Data"),
            base.join(r"ProgramData\Task Control"),
        ];
        w.finish();
        w
    }

    /// Another app that is installed.
    pub(super) fn add_other(&mut self, name: &str, publisher: &str, folder: Option<PathBuf>) {
        self.add_name(name.into(), publisher);
        self.others.extend(folder);
    }
}

type Done<T = ()> = Result<T, String>;

/// A folder of Windows, or of the user of `token`.
pub(super) fn known_folder(id: &GUID, token: Option<HANDLE>) -> Done<PathBuf> {
    // SAFETY: Windows allocates the text; it is freed once.
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, token).map_err(|e| e.message())?;
        let path = String::from_utf16(text.as_wide());
        CoTaskMemFree(Some(text.0 as _));
        Ok(path.map_err(|e| e.to_string())?.into())
    }
}

fn names_below(path: &Path, root: &Path) -> Vec<String> {
    let parts = path.components().skip(root.components().count());
    parts
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// The list of Store apps. Use only this: the `windows` crate keeps a pointer to what makes it, and
/// Windows drops that when the last thread is done with COM. So COM stays for good from here on.
pub(super) fn packages() -> windows::core::Result<PackageManager> {
    static KEPT: OnceLock<windows::core::Result<()>> = OnceLock::new();
    // SAFETY: plain call; it is never undone.
    let keep = || unsafe { CoIncrementMTAUsage() }.map(|_| ());
    KEPT.get_or_init(keep).clone()?;
    PackageManager::new()
}

fn all_inside(files: &[PathBuf], folder: &Path) -> bool {
    !files.is_empty() && files.iter().all(|f| inside(f, folder))
}

/// A text of an entry. A value of another type is none: Windows does not read it either.
fn text_of(root: Root, key: &str, name: &str) -> Done<Option<String>> {
    match reg::text(root, key, name) {
        Err(e) if e.code() == ERROR_UNSUPPORTED_TYPE.to_hresult() => Ok(None),
        text => text.map_err(|e| format!("{key}: {}", e.message())),
    }
}

/// Nobody may read this synchronised folder, and its name, as in `OneDrive!<SID>!Personal`, says that
/// it is of somebody other than `sid`.
///
/// shortcut: as in `read_entries`, what another user has outside the profile is then not known.
fn is_closed_of_another(e: &windows::core::Error, name: &str, sid: &str) -> bool {
    let is_sid = |part: &&str| {
        let rest = part.get(..4).filter(|s| s.eq_ignore_ascii_case("S-1-"));
        rest.is_some() && part[4..].bytes().all(|b| b == b'-' || b.is_ascii_digit())
    };
    let mut sids = name.split(['!', '|']).filter(is_sid).peekable();
    e.code() == ERROR_ACCESS_DENIED.to_hresult()
        && sids.peek().is_some()
        && sids.all(|s| !s.eq_ignore_ascii_case(sid))
}

/// Said of a damaged Store app, whose folder is gone.
fn has_no_folder(e: &windows::core::Error) -> bool {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_NOT_FOUND]
        .iter()
        .any(|none| e.code() == none.to_hresult())
}

/// The DLL of a service that runs in a process with others.
fn service_dll(id: &str) -> Done<Option<String>> {
    /// Parts of Windows whose keys not everybody can read. Their DLLs are in its own folder.
    const CLOSED: [&str; 2] = ["lmhosts", "nsi"];
    let key = format!(r"SYSTEM\CurrentControlSet\Services\{id}");
    for key in [format!(r"{key}\Parameters"), key] {
        match text_of(Root::Machine, &key, "ServiceDll") {
            Ok(Some(dll)) if !dll.is_empty() => return Ok(Some(dll)),
            Err(_) if CLOSED.iter().any(|c| c.eq_ignore_ascii_case(id)) => {}
            other => drop(other?),
        }
    }
    Ok(None)
}

fn unknown(text: &str) -> String {
    tf!("A name in {text} is not known", text = text)
}

/// `Name_1.2.3.4_x64__hash` belongs to `Name_hash`.
fn family_of(full: &str) -> Option<String> {
    let parts: Vec<_> = full.split('_').collect();
    match parts[..] {
        [name, _, _, _, hash] if !name.is_empty() && !hash.is_empty() => {
            Some(format!("{name}_{hash}"))
        }
        _ => None,
    }
}

/// The file of a process, without opening that: so it is told of protected ones too. `None`: it has
/// ended; or it is a part of Windows without a file, such as "System", "Secure System", "Registry"
/// and "Memory Compression"; or the file is on a volume without a letter, where nothing is offered.
fn image_of(pid: u32) -> Done<Option<PathBuf>> {
    #[repr(C)]
    struct Ask {
        pid: usize,
        name: UNICODE_STRING,
    }
    let mut buf = vec![0u16; 32_767];
    let mut ask = Ask {
        pid: pid as usize,
        name: UNICODE_STRING {
            Length: 0,
            MaximumLength: (buf.len() * 2) as u16,
            Buffer: PWSTR(buf.as_mut_ptr()),
        },
    };
    const PROCESS_ID_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(88);
    // SAFETY: the sizes are those of `ask` and of the buffer it names.
    let status = unsafe {
        NtQuerySystemInformation(
            PROCESS_ID_INFORMATION,
            (&raw mut ask).cast::<c_void>(),
            size_of::<Ask>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status == STATUS_INVALID_CID {
        return Ok(None);
    }
    status.ok().map_err(|e| e.message())?;
    let native = buf.get(..ask.name.Length as usize / 2).unwrap_or_default();
    let native = String::from_utf16_lossy(native);
    Ok(control::dos_path(&native).map(PathBuf::from))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::uninstall::keys::tests::Lab;
    use crate::uninstall::remove::tests::{make_junction, Dir};
    use crate::uninstall::{id, Origin};

    pub(in super::super) fn app(origin: Origin, name: &str, folder: Option<PathBuf>) -> App {
        App {
            id: id(origin, name),
            origin,
            name: name.into(),
            publisher: "Acme Software Inc.".into(),
            version: "1.0".into(),
            size: None,
            date: None,
            last_used: None,
            icon: None,
            folder,
            named: false,
            how: How::Missing,
        }
    }

    const YES: Yes = Ok(());

    /// Writes a `.lnk`.
    pub(in super::super) fn make_link(path: &Path, target: &Path) {
        use windows::core::Interface;
        use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        let _com = Com::start();
        // SAFETY: COM calls with texts that end with NUL.
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(&HSTRING::from(target)).unwrap();
            let file: IPersistFile = link.cast().unwrap();
            file.Save(&HSTRING::from(path), true).unwrap();
        }
    }

    #[test]
    fn a_link_in_a_menu_is_judged_by_what_it_starts() {
        let dir = Dir::new("menu");
        let own = dir.folder(r"PF\Foo");
        let mine = dir.file(r"PF\Foo\foo.exe");
        let other = dir.file(r"PF\Bar\bar.exe");
        let text = dir.file(r"Documents\letter.txt");
        let w = World::test(&dir.0, &app(Origin::Machine, "Foo", Some(own)));
        for place in ["Desktop", r"ProgramData\Microsoft\Windows\Start Menu"] {
            let link = dir.folder(place).join("Foo.lnk");
            for (target, want) in [
                (&mine, YES),
                (&dir.0.join(r"PF\none\x.exe"), YES),
                (&other, Err(OTHER)),
                (&dir.0.join(r"Windows\none.exe"), Err(WINDOWS)),
                (&text, Err(OTHER)),
            ] {
                make_link(&link, target);
                assert_eq!(w.may_remove(&What::File(link.clone())), want, "{target:?}");
            }
            fs::write(&link, "no link").unwrap();
            assert_eq!(w.may_remove(&What::File(link)), Err(NOT_SAFE));
        }
        let what = What::File(mine.clone());
        assert_eq!(w.may_remove(&what), YES, "files elsewhere are not asked");
    }

    /// Documents can be moved to a drive of their own.
    #[test]
    fn a_drive_full_of_the_users_files() {
        let dir = Dir::new("drive");
        let foo = dir.folder(r"PF\Foo");
        let mut w = World::test(&dir.0, &app(Origin::Machine, "Foo", None));
        assert_eq!(w.may_offer(&foo), YES);
        let drive = foo.ancestors().last().unwrap().to_path_buf();
        w.yours.push(drive.clone());
        // Unread or not: what is known stays.
        let _ = w.read_clouds(
            &Desk {
                sid: w.sid.clone(),
                donors: Vec::new(),
            },
            &app(Origin::Machine, "Foo", None),
        );
        w.finish();
        assert!(w.yours.contains(&drive));
        assert_eq!(w.may_offer(&foo), Err(YOURS));
    }

    #[test]
    fn the_table_of_folders() {
        let dir = Dir::new("table");
        let own = dir.folder(r"Drive\Games\Foo");
        for name in [
            r"PF\Foo",
            r"PF\Foo.Net",
            r"PF\Acme\Foo",
            r"PF\Acme\Bar\x",
            r"PF\Common Files\Foo",
            r"PF\Microsoft Foo",
            r"PF\Windows Foo",
            r"PF\In Use\bin",
            r"PF\Served",
            r"PF\Bar",
            r"PF\Beta",
            r"PF\Holder\Inner\Bar2",
            r"Local\Acme\Foo",
            r"Local\Programs\Foo",
            r"Local\Packages\Foo_abc",
            r"Local\Packages\Other_abc",
            r"Local\Temp\Foo",
            r"Roaming\Foo",
            r"Roaming\Empty Maker",
            r"ProgramData\Microsoft\Foo",
            r"ProgramData\Task Control",
            r"ProgramData\Package Cache\x",
            r"Windows\Foo",
            r"Documents\Foo",
            r"Desktop\Foo",
            r"Drive\Other",
            r"Task Control Data\removed",
            r"victim\Foo",
        ] {
            dir.folder(name);
        }
        dir.file(r"Desktop\Foo.lnk");
        dir.file(r"Desktop\Foo.txt");
        dir.file(r"Local\CrashDumps\foo.exe.123.dmp");
        dir.file(r"PF\In Use\bin\run.exe");
        make_junction(&dir.folder(r"PF\Joined"), &dir.0.join("victim")).unwrap();
        make_junction(&dir.folder(r"PF\link"), &dir.0.join("victim")).unwrap();

        let mut w = World::test(&dir.0, &app(Origin::Machine, "Foo", Some(own)));
        w.family = Some("Foo_abc".into());
        w.add_other("Bar", "Acme Software", Some(dir.0.join(r"PF\Acme\Bar")));
        w.add_other("Beta 2.0 (x64)", "Beta Ltd", None);
        w.add_other("Third", "Other", Some(dir.0.join(r"PF\Holder\Inner")));
        w.busy.push(dir.0.join(r"PF\In Use\bin\run.exe"));
        w.busy.push(dir.0.join(r"PF\Served\service.exe"));

        for (path, want) in [
            (r"PF\Foo", YES),
            (r"pf\FOO", YES),
            (r"PF\Foo.Net", YES),
            (r"PF\Acme\Foo", YES),
            (r"Local\Acme\Foo", YES),
            (r"Local\Programs\Foo", YES),
            (r"Local\Packages\Foo_abc", YES),
            (r"Local\Temp\Foo", YES),
            (r"Local\CrashDumps\foo.exe.123.dmp", YES),
            (r"Roaming\Foo", YES),
            (r"Desktop\Foo.lnk", YES),
            (r"Drive\Games\Foo", YES),
            // Shared folders.
            ("PF", Err(SHARED)),
            ("Local", Err(SHARED)),
            ("Roaming", Err(SHARED)),
            (r"Local\Temp", Err(SHARED)),
            (r"Local\Programs", Err(SHARED)),
            (r"Local\Packages", Err(SHARED)),
            (r"Local\CrashDumps", Err(SHARED)),
            ("", Err(SHARED)),
            (r"Drive\Games", Err(SHARED)),
            (r"Drive\Other", Err(SHARED)),
            // Not plain.
            (r"PF\", Err(PLAIN)),
            (r"PF\Foo\", Err(PLAIN)),
            (r"PF\Foo\..\Bar", Err(PLAIN)),
            (r"PF\.\Foo", Err(PLAIN)),
            (r"PF\\Foo", Err(PLAIN)),
            (r"PF/Foo", Err(PLAIN)),
            (r"PF\Foo:x", Err(PLAIN)),
            (r"PF\Foo::$INDEX_ALLOCATION", Err(PLAIN)),
            (r"PF\Foo.", Err(PLAIN)),
            (r"PF\Foo ", Err(PLAIN)),
            (r"PF\Foo*", Err(PLAIN)),
            (r"PF\nul", Err(PLAIN)),
            (r"PF\Foo.{21EC2020-3AEA-1069-A2DD-08002B30309D}", Err(PLAIN)),
            (r"PF\COM1.txt", Err(PLAIN)),
            ("PF\\Foo\0", Err(PLAIN)),
            // Windows and us.
            (r"Windows\Foo", Err(SHARED)),
            (r"PF\Common Files", Err(WINDOWS)),
            (r"PF\Common Files\Foo", Err(WINDOWS)),
            (r"PF\Microsoft Foo", Err(WINDOWS)),
            (r"PF\Windows Foo", Err(WINDOWS)),
            (r"ProgramData\Microsoft", Err(SHARED)), // the start menu is in it
            (r"ProgramData\Microsoft\Foo", Err(WINDOWS)),
            (r"ProgramData\Package Cache\x", Err(WINDOWS)),
            (r"ProgramData\Task Control", Err(OURS)),
            (r"Task Control Data\removed", Err(SHARED)),
            // Other apps.
            (r"PF\Acme", Err(OTHER)),
            (r"PF\Acme\Bar", Err(OTHER)),
            (r"PF\Acme\Bar\x", Err(OTHER)),
            (r"PF\Bar", Err(OTHER)),
            (r"PF\Beta", Err(OTHER)),
            (r"PF\Holder", Err(OTHER)),
            (r"PF\Holder\Inner", Err(OTHER)),
            (r"PF\Holder\Inner\Bar2", Err(OTHER)),
            (r"Local\Packages\Other_abc", Err(OTHER)),
            // Files of the user.
            ("Documents", Err(YOURS)),
            (r"Documents\Foo", Err(YOURS)),
            (r"Desktop\Foo", Err(YOURS)),
            (r"Desktop\Foo.txt", Err(YOURS)),
            // Links, in use, gone.
            (r"PF\Joined", Err(LINK)),
            (r"PF\link\Foo", Err(LINK)),
            (r"PF\In Use", Err(USED)),
            (r"PF\In Use\bin", Err(USED)),
            (r"PF\In Use\bin\run.exe", Err(USED)),
            (r"PF\Served", YES), // its file is not there, and so protects nothing: see below
            (r"PF\Not there", Err(GONE)),
        ] {
            let full = PathBuf::from(format!(r"{}\{path}", dir.0.display()));
            let full = if path.is_empty() { dir.0.clone() } else { full };
            let got = w.may_offer(&full);
            if path == r"PF\Served" {
                assert_eq!(
                    got,
                    Err(USED),
                    "a service whose file is missing still counts"
                );
                continue;
            }
            assert_eq!(got, want, "{path}");
        }
        for (path, want) in [
            (r"C:\", SHARED),
            ("C:", PLAIN),
            ("", PLAIN),
            ("Foo", PLAIN),
            (r"\Foo", PLAIN),
            (r"C:Foo", PLAIN),
            (r"\\pc\share\Foo", PLAIN),
            (r"\\?\C:\Foo", PLAIN),
            (r"\\.\C:\Foo", PLAIN),
            (r"\??\C:\Foo", PLAIN),
        ] {
            assert_eq!(w.may_offer(Path::new(path)), Err(want), "{path}");
        }
        assert!(w.may_offer(&dir.0.join(r"PF\FOO~1")).is_err());

        // One part could not be read, or nothing was.
        let foo = dir.0.join(r"PF\Foo");
        w.unread.push("Services".into());
        w.finish();
        assert_eq!(w.may_offer(&foo), Err(UNREAD));
        assert_eq!(World::default().may_offer(&foo), Err(UNREAD));
    }

    /// What an entry names is no reason to take a folder of everybody.
    #[test]
    fn folders_that_an_entry_claims() {
        let dir = Dir::new("claimed");
        for (path, want) in [
            ("PF", Err(SHARED)),
            ("Local", Err(SHARED)),
            (r"Roaming\Microsoft", Err(SHARED)),
            (r"Windows\System", Err(WINDOWS)),
            ("Documents", Err(YOURS)),
            (r"Documents\Foo", Err(YOURS)),
            (r"Drive\Games", Err(SHARED)),
            (r"Drive\Program Files", Err(SHARED)),
            (r"Drive\Windows\x", Err(WINDOWS)),
            (r"Drive\Common Files\x", Err(WINDOWS)),
            (r"Drive\Windows.old", Err(WINDOWS)),
            (r"Drive\inetpub", Err(WINDOWS)),
            (r"Drive\$WinREAgent", Err(WINDOWS)),
            (r"Task Control Data", Err(OURS)),
            (r"Task Control Data\removed", Err(OURS)),
            (r"Drive\Foo", YES),
            // Only the folder itself, nothing in it.
            (r"PF\Acme", YES),
        ] {
            let folder = dir.folder(path);
            let w = World::test(&dir.0, &app(Origin::Machine, "Foo", Some(folder.clone())));
            assert_eq!(w.may_offer(&folder), want, "{path}");
        }
        // Everything that is above one of ours, of the user, or of the places.
        let above = World::test(&dir.0, &app(Origin::Machine, "Foo", Some(dir.0.clone())));
        assert_eq!(above.may_offer(&dir.0), Err(SHARED));
        // Another app is in it.
        let folder = dir.folder(r"Drive\Foo");
        let mut w = World::test(&dir.0, &app(Origin::Machine, "Foo", Some(folder.clone())));
        w.add_other("Part", "Other", Some(folder.join(r"games\Part")));
        assert_eq!(w.may_offer(&folder), Err(OTHER));
        // An entry of one user has no say in what belongs to all.
        dir.folder(r"PF\Antivirus");
        let w = World::test(
            &dir.0,
            &app(Origin::User, "Foo", Some(dir.0.join(r"PF\Antivirus"))),
        );
        assert_eq!(w.may_offer(&dir.0.join(r"PF\Antivirus")), Err(RIGHTS));
        assert!(!w.with_our_rights(&dir.0.join(r"PF\Antivirus")));
    }

    #[test]
    fn our_own_rights_are_not_for_the_folders_of_the_user() {
        let dir = Dir::new("rights");
        let mut w = World::test(&dir.0, &app(Origin::Machine, "Foo", None));
        w.profile = Some(dir.0.join("Profile"));
        for (path, ours) in [
            (r"PF\Foo", true),
            (r"ProgramData\Foo", true),
            (r"ProgramData\Microsoft\Windows\Start Menu\Foo.lnk", true),
            (r"Drive\Foo", true),
            (r"Local\Foo", false),
            (r"Local\Temp\Foo", false),
            (r"Roaming\Foo", false),
            (r"Roaming\Microsoft\Windows\Start Menu\Foo.lnk", false),
            (r"Desktop\Foo.lnk", false),
            (r"Profile\Foo", false),
        ] {
            assert_eq!(w.with_our_rights(&dir.0.join(path)), ours, "{path}");
        }
    }

    #[test]
    fn a_maker_is_not_an_app() {
        let dir = Dir::new("maker");
        let w = World::test(&dir.0, &app(Origin::Machine, "Foo", None));
        let maker = dir.folder(r"Roaming\Acme");
        assert_eq!(w.may_offer(&maker), YES, "empty");
        dir.folder(r"Roaming\Acme\Anything");
        assert_eq!(w.may_offer(&maker), Err(SHARED));
        // The only app of a maker of the same name.
        let mut same = app(Origin::Machine, "Acme 3.1 (x64)", None);
        same.publisher = "Acme, Inc.".into();
        let mut w = World::test(&dir.0, &same);
        assert_eq!(w.may_offer(&maker), YES);
        w.add_other("Something", "ACME GmbH", None);
        assert_eq!(w.may_offer(&maker), Err(OTHER));
    }

    /// Data that two installed apps share is not offered when one of them goes.
    #[test]
    fn the_same_app_twice() {
        let dir = Dir::new("twice");
        let of = |name: &str, publisher: &str, others: &[(&str, &str)]| {
            let mut a = app(Origin::Machine, name, None);
            a.publisher = publisher.into();
            let mut w = World::test(&dir.0, &a);
            for (name, publisher) in others {
                w.add_other(name, publisher, None);
            }
            w
        };
        let chrome = ("Google Chrome", "Google LLC");
        let firefox = ("Mozilla Firefox (x64 en-US)", "Mozilla");
        for (gone, others, path, want) in [
            // For one user and for all.
            (chrome, &[chrome][..], r"Local\Google\Chrome", Err(OTHER)),
            (chrome, &[chrome], r"Local\Chrome", Err(OTHER)),
            (
                chrome,
                &[chrome],
                r"Local\CrashDumps\chrome.exe.1.dmp",
                Err(OTHER),
            ),
            (chrome, &[], r"Local\Google\Chrome", YES),
            // Another app of the maker goes.
            (
                ("Google Drive", "Google LLC"),
                &[chrome],
                r"Local\Google\Chrome",
                Err(OTHER),
            ),
            (
                ("Google Drive", "Google LLC"),
                &[chrome],
                r"Local\Chrome",
                Err(OTHER),
            ),
            (
                ("Google Drive", "Google LLC"),
                &[chrome],
                r"Local\Google\Drive",
                YES,
            ),
            (
                ("Mozilla Thunderbird", "Mozilla"),
                &[firefox],
                r"Roaming\Mozilla\Firefox",
                Err(OTHER),
            ),
            (
                ("Mozilla Thunderbird", "Mozilla"),
                &[firefox],
                r"Roaming\Mozilla\Firefox\Profiles",
                Err(OTHER),
            ),
            // Versions and editions.
            (
                ("Autodesk AutoCAD 2024", "Autodesk, Inc."),
                &[("Autodesk AutoCAD 2025", "Autodesk")],
                r"Roaming\Autodesk\AutoCAD",
                Err(OTHER),
            ),
            (
                firefox,
                &[("Mozilla Firefox ESR (x64 de)", "Mozilla")],
                r"Roaming\Mozilla\Firefox",
                Err(OTHER),
            ),
            // Another maker's app of a similar kind says nothing about ours.
            (
                ("Foxit Reader", "Foxit"),
                &[("Adobe Reader", "Adobe Inc.")],
                r"Roaming\Foxit\Reader",
                YES,
            ),
            (
                ("Foxit Reader", "Foxit"),
                &[("Adobe Reader", "Adobe Inc.")],
                r"Roaming\Reader",
                Err(OTHER),
            ),
            (
                ("Foxit Reader", "Foxit"),
                &[("Adobe Reader", "Adobe Inc.")],
                r"Roaming\Foxit Reader",
                YES,
            ),
        ] {
            let path = if path.ends_with(".dmp") {
                dir.file(path)
            } else {
                dir.folder(path)
            };
            let w = of(gone.0, gone.1, others);
            assert_eq!(w.may_offer(&path), want, "{gone:?} {path:?}");
        }
        // The same for keys.
        let lab = Lab::new("Twice");
        let name = lab.top.rsplit_once('\\').unwrap().1;
        let both = format!("TaskControlTest {}", name.replace(' ', "x"));
        let mut mine = app(Origin::User, &both, None);
        mine.publisher = "TaskControlTest".into();
        let key = format!(r"Software\TaskControlTest\{}", name.replace(' ', "x"));
        reg::create(Root::User, &key, false).unwrap();
        let mut w = World::test(&dir.0, &mine);
        let alone = w.may_offer_key(&lab.hive, &key);
        w.add_other(&both, "TaskControlTest", None);
        let twice = w.may_offer_key(&lab.hive, &key);
        w.own = Named::new("Else", "TaskControlTest");
        let other = w.may_offer_key(&lab.hive, &key);
        keys::delete(&lab.hive, &key).unwrap();
        assert_eq!((alone, twice, other), (YES, Err(OTHER), Err(OTHER)));
    }

    #[test]
    fn what_an_entry_says_about_its_folder() {
        let folder = PathBuf::from(r"C:\Program Files\Foo");
        let mut a = app(Origin::Machine, "Foo", Some(folder));
        let world = |a: &App| World::of(a, "S-1-1", Env::default(), Env::default());
        assert!(!world(&a).proven && !world(&a).msi);
        a.icon = Some(r"C:\Program Files\Foobar\a.exe".into());
        assert!(!world(&a).proven);
        a.icon = Some(r"c:\program files\foo\a.exe".into());
        assert!(world(&a).proven);
        a.icon = None;
        a.how = How::Command(r"C:\Program Files\Foo\bin\u.exe /S".into());
        assert!(world(&a).proven);
        // Not by itself, where neither the entry nor the name says that the folder is the app's.
        a.folder = Some(r"C:\Program Files\Foo\bin".into());
        assert!(!world(&a).proven);
        a.publisher = "Bin Ltd".into();
        assert!(world(&a).proven, "the maker's");
        a.publisher = String::new();
        a.named = true;
        assert!(world(&a).proven);
        a.how = How::Msi("{1}".into());
        assert!(!world(&a).proven && world(&a).msi);
    }

    #[test]
    fn names_and_makers() {
        for (name, want) in [
            ("Foo", "foo"),
            ("Foo Bar 3.1.2 (x64)", "foobar"),
            ("7-Zip 23.01 (x64)", "7zip"),
            ("Foo v2", "foo"),
            ("Visual Thing", "visualthing"),
            ("", ""),
        ] {
            assert_eq!(product(name), want, "{name}");
        }
        assert_eq!(makers("Acme Software Inc."), ["acmesoftware", "acme"]);
        assert_eq!(makers("Acme, Inc"), ["acme"]);
        assert!(makers("Inc.").is_empty() && makers(" ").is_empty());
    }

    #[test]
    fn the_family_of_a_package() {
        let full = "Maker.App_1.2.3.4_x64__8wekyb3d8bbwe";
        assert_eq!(family_of(full).as_deref(), Some("Maker.App_8wekyb3d8bbwe"));
        assert_eq!(family_of("Maker.App"), None);
    }

    #[test]
    fn gone_means_that_its_drive_says_so() {
        let dir = Dir::new("gone");
        let file = dir.file("there.exe");
        assert!(!is_gone(&file) && is_gone(&dir.0.join("not.exe")));
        assert!(is_gone(&dir.0.join(r"no folder\not.exe")));
        let free = ('D'..='Z').rev().map(|c| PathBuf::from(format!(r"{c}:\")));
        for root in free.filter(|r| !r.exists()).take(1) {
            assert!(!is_gone(&root.join("x.exe")), "{root:?}");
        }
        assert!(!is_gone(Path::new(r"\\pc\share\x.exe")) && !is_gone(Path::new("x.exe")));
        let how = |p: &Path| How::Command(format!("\"{}\" /x", p.display()));
        assert!(!uninstaller_gone(&how(&file), &Env::default()));
        assert!(uninstaller_gone(
            &how(&dir.0.join("not.exe")),
            &Env::default()
        ));
        assert!(!uninstaller_gone(
            &How::Command("something".into()),
            &Env::default()
        ));
        assert!(!uninstaller_gone(&How::Msi("{1}".into()), &Env::default()));
    }

    #[test]
    fn a_link_to_nowhere_is_not_gone() {
        let dir = Dir::new("gone link");
        let away = dir.folder("away");
        make_junction(&dir.folder("link"), &away).unwrap();
        fs::remove_dir(&away).unwrap();
        assert!(!is_gone(&dir.0.join(r"link\x.exe")));
        assert!(!is_gone(&dir.0.join(r"link\in\x.exe")));
    }

    /// Only what is known to mean nothing is passed over.
    #[test]
    fn what_cannot_be_read_is_told() {
        let lab = Lab::new("Unread");
        let key = &lab.top;
        reg::set_number(Root::User, key, "InstallLocation", 7).unwrap();
        reg::set_text(Root::User, key, "DisplayName", "Foo").unwrap();
        let text = |key: &str, name| text_of(Root::User, key, name);
        assert_eq!(text(key, "InstallLocation"), Ok(None), "of another type");
        assert_eq!(text(key, "DisplayName"), Ok(Some("Foo".into())));
        assert_eq!(text(key, "none"), Ok(None));
        assert_eq!(text(&format!(r"{key}\none"), "x"), Ok(None));
        // One that nobody but Windows can read.
        assert!(text_of(Root::Machine, r"SECURITY", "x").is_err());

        let me = image_of(std::process::id()).unwrap().unwrap();
        assert!(same_path(&me, &std::env::current_exe().unwrap()));
        assert_eq!(image_of(4), Ok(None), "Windows itself");
        assert_eq!(image_of(0x7fff_fffc), Ok(None), "ended");
        let error = |e: windows::Win32::Foundation::WIN32_ERROR| windows::core::Error::from(e);
        assert!(has_no_folder(&error(ERROR_NOT_FOUND)));
        assert!(!has_no_folder(&error(
            windows::Win32::Foundation::ERROR_ACCESS_DENIED
        )));
    }

    /// Endings in the names of folders, and what other programs write in odd ways.
    #[test]
    fn folders_that_end_like_files() {
        let dir = Dir::new("endings");
        let mine = dir.folder(r"PF\Foo.Company");
        let live = dir.file(r"PF\Foo.Company\svc.exe");
        dir.folder(r"PF\monday.com");
        let mut w = World::test(&dir.0, &app(Origin::Machine, "Foo.Company", None));
        assert_eq!(w.may_offer(&dir.0.join(r"PF\monday.com")), YES);
        for text in [
            dir.0.join(r"PF\monday.com").display().to_string(),
            format!("{}/PF/monday.com/", dir.0.display()),
        ] {
            let mut w = w.clone();
            w.others = folders(&text);
            w.finish();
            assert_eq!(w.may_offer(&dir.0.join(r"PF\monday.com")), Err(OTHER));
            assert_eq!(w.may_offer(&mine), YES);
        }
        let command = format!("{} -k", live.display());
        assert_eq!(w.command_ours(&command), Err(OTHER), "it is there");
        assert!(!uninstaller_gone(
            &How::Command(command.clone()),
            &Env::default()
        ));
        fs::remove_file(&live).unwrap();
        assert_eq!(w.command_ours(&command), YES);
        w.windows.push(dir.0.join("PF"));
        assert_eq!(w.command_ours(&command), Err(WINDOWS));
    }

    #[test]
    fn keys_of_the_registry() {
        let lab = Lab::new("Guarded");
        let name = lab.top.rsplit_once('\\').unwrap().1.to_string();
        let dir = Dir::new("keys");
        let mut mine = app(Origin::User, &name, None);
        mine.publisher = "TaskControlTest".into();
        let mut w = World::test(&dir.0, &mine);
        let user = &lab.hive;
        assert_eq!(w.may_offer_key(user, &lab.top), YES);
        assert_eq!(w.may_offer_key(user, &lab.top.to_uppercase()), YES);
        // The key of its maker, which has other keys.
        assert_eq!(
            w.may_offer_key(user, r"Software\TaskControlTest"),
            Err(SHARED)
        );
        for (key, want) in [
            ("Software", SHARED),
            ("", PLAIN),
            (r"Software\", PLAIN),
            (r"Software\\x", PLAIN),
            ("Environment", SHARED),
            (r"Software\Microsoft", WINDOWS),
            (r"Software\Microsoft\Foo", WINDOWS),
            (r"software\classes\Foo", WINDOWS),
            (r"Software\Policies", WINDOWS),
            (r"Software\WOW6432Node", SHARED),
            (r"Software\Clients\x", WINDOWS),
            (r"Software\RegisteredApplications", WINDOWS),
            (r"Software\a\b\c", SHARED),
        ] {
            assert_eq!(w.may_offer_key(user, key), Err(want), "{key}");
        }
        let deeper = lab.key("deeper");
        assert_eq!(w.may_offer_key(user, &deeper), Err(SHARED));
        assert_eq!(
            w.may_offer_key(&Hive::User("S-1-5-21-1".into()), &lab.top),
            Err(YOURS)
        );
        assert_eq!(
            w.may_offer_key(&Hive::Machine, r"SOFTWARE\Foo"),
            Err(RIGHTS)
        );
        assert_eq!(World::default().may_offer_key(user, &lab.top), Err(UNREAD));
        // Another app has something in it, or its name.
        lab.key("Second App");
        w.add_other("Second App 2", "Other", None);
        assert_eq!(w.may_offer_key(user, &lab.top), Err(OTHER));
        let mut w = World::test(&dir.0, &mine);
        w.add_other(&name, "Other", None);
        assert_eq!(w.may_offer_key(user, &lab.top), Err(OTHER));
        // A link in it.
        lab.link("link", &lab.kernel(&deeper)).unwrap();
        assert_eq!(
            World::test(&dir.0, &mine).may_offer_key(user, &lab.top),
            Err(LINK)
        );

        let w = World::test(&dir.0, &app(Origin::Machine, "Foo", None));
        for key in [
            r"SOFTWARE\Microsoft\Windows",
            r"SOFTWARE\WOW6432Node\Microsoft",
            r"SOFTWARE\WOW6432Node\Classes",
            r"SYSTEM\CurrentControlSet\Services\Dhcp",
            r"SOFTWARE",
            r"SOFTWARE\WOW6432Node",
            r"SOFTWARE\ODBC",
        ] {
            assert!(w.may_offer_key(&Hive::Machine, key).is_err(), "{key}");
        }
    }

    #[test]
    fn entries_only_if_their_program_is_gone_or_goes() {
        let dir = Dir::new("entries");
        let own = dir.folder(r"PF\Foo");
        let there = dir.file(r"PF\Foo\foo.exe");
        let other = dir.file(r"PF\Bar\bar.exe");
        let mut w = World::test(&dir.0, &app(Origin::Machine, "Foo", Some(own)));
        let value = |text: &str| {
            let data = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes);
            (1, data.collect::<Vec<u8>>())
        };
        let command = |p: &Path| value(&format!("\"{}\" -tray", p.display()));
        assert_eq!(w.starts_ours(&Hive::Machine, command(&there)), YES);
        assert_eq!(w.starts_ours(&Hive::Machine, command(&other)), Err(OTHER));
        assert_eq!(
            w.starts_ours(&Hive::Machine, command(&dir.0.join(r"PF\Bar\not.exe"))),
            YES
        );
        assert_eq!(
            w.starts_ours(&Hive::Machine, command(&dir.0.join(r"Windows\not.exe"))),
            Err(WINDOWS)
        );
        assert_eq!(
            w.starts_ours(&Hive::Machine, value("foo.exe")),
            Err(NOT_SAFE)
        );
        assert_eq!(
            w.starts_ours(&Hive::Machine, (3, vec![1, 2])),
            Err(NOT_SAFE)
        );
        // By the names of its owner, and not said to be gone if one is not known.
        let mine = "%MINE%\\not.exe";
        assert_eq!(w.starts_ours(&Hive::Machine, value(mine)), Err(NOT_SAFE));
        // Something else is in that folder too.
        w.add_other("Part", "Other", Some(dir.0.join(r"PF\Foo\part")));
        assert_eq!(w.starts_ours(&Hive::Machine, command(&there)), Err(OTHER));

        let user = Hive::User(w.sid.clone());
        for key in [
            r"Software\Foo",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunX",
        ] {
            let what = What::Value(user.clone(), key.into(), "x".into());
            assert_eq!(w.may_remove(&what), Err(NOT_SAFE), "{key}");
        }
        let run = r"software\microsoft\windows\currentversion\run";
        let gone = What::Value(user.clone(), run.into(), "TaskControlTest none".into());
        assert_eq!(w.may_remove(&gone), Err(GONE));
        let paths = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
        for key in [paths.to_string(), format!(r"{paths}\a.exe\b")] {
            assert!(w.may_remove(&What::Key(user.clone(), key)).is_err());
        }
        for (what, want) in [
            (What::Service("Dhcp".into()), WINDOWS),
            (What::Service("no such service".into()), GONE),
            (What::File(dir.0.join(r"PF\Bar")), NOT_SAFE),
            (What::Folder(other), NOT_SAFE),
        ] {
            assert!(
                w.may_remove(&what)
                    .is_err_and(|e| [want, "It is still running"].contains(&e)),
                "{what:?}"
            );
        }
        let w = World::test(&dir.0, &app(Origin::User, "Foo", None));
        assert_eq!(w.may_remove(&What::Service("Dhcp".into())), Err(RIGHTS));
    }

    #[test]
    fn only_closed_folders_of_somebody_else_are_passed_over() {
        let me = "S-1-5-21-1-2-3-1001";
        let denied: windows::core::Error = ERROR_ACCESS_DENIED.into();
        for (name, want) in [
            ("OneDrive!S-1-5-21-1-2-3-1002!Personal|abc", true),
            ("OneDrive!S-1-5-21-1-2-3-1001!Personal|abc", false),
            ("OneDrive!s-1-5-21-1-2-3-1001!Personal", false),
            ("A!S-1-5-21-1-2-3-1002!S-1-5-21-1-2-3-1001", false),
            ("OneDrive!Personal", false),
            ("OneDrive!S-1-x!Personal", false),
            ("", false),
        ] {
            assert_eq!(is_closed_of_another(&denied, name, me), want, "{name}");
        }
        let other = "OneDrive!S-1-5-21-1-2-3-1002!Personal";
        assert!(!is_closed_of_another(
            &ERROR_FILE_NOT_FOUND.into(),
            other,
            me
        ));
    }

    /// PF 6: reads this PC and changes nothing.
    #[test]
    fn this_pc() {
        let desk = Desk::read().unwrap();
        let begun = std::time::Instant::now();
        let w = World::read(&desk, &app(Origin::Machine, "No such app", None));
        println!(
            "{:?}: {} places, {} names, {} folders of apps, {} of users, {} files in use, unread: {:?}",
            begun.elapsed(),
            w.places.len(),
            w.names.len(),
            w.others.len(),
            w.yours.len(),
            w.busy.len(),
            w.unread
        );
        assert!(w.places.len() >= 6 && !w.busy.is_empty());
        // All of it can be read, or nothing would ever be offered.
        assert!(w.unread.is_empty(), "{:?}", w.unread);
        let own = std::env::current_exe().unwrap();
        assert!(
            w.busy.iter().any(|b| same_path(b, &own)),
            "our own file runs"
        );
        for id in [
            "ProgramFiles",
            "ProgramData",
            "LOCALAPPDATA",
            "SystemRoot",
            "USERPROFILE",
        ] {
            let path = PathBuf::from(std::env::var(id).unwrap());
            assert!(w.may_offer(&path).is_err(), "{path:?}");
        }
    }
}
