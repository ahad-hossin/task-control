//! Browser extensions. E4.
//!
//! The browsers keep each extension in a folder, or as Firefox does, list them in one file. Both
//! are only read. Everything in them is made by strangers, and any program of the user can write
//! there: it is all limited, links are not followed, and names are cleaned when they are stored.
//! What is installed is private: no name may appear in an error or in the output of a test.
//!
//! JSON is read here and not by `Windows.Data.Json`: that refuses the comments browsers allow, and
//! kept 100 MB after reading 300 files of 1 MB.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{c_void, OsStr};
use std::fs::{symlink_metadata, File};
use std::io::{Error, ErrorKind, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{Result, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, NTSTATUS, UNICODE_STRING, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    GetFileType, GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, FILE_NOTIFY_CHANGE,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_TYPE_DISK,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

use super::watch::{few, Ctx, Source, Sources};
use super::{Event, Kind, Who};
use crate::apps::{clean, MAX_NAME};
use crate::recorder::Shared;

/// shortcut: profiles past the 25th are not looked at, because each needs a handle; a second
/// waiting thread is needed for more.
const MAX_PROFILES: usize = 25;
const MAX_EXTENSIONS: usize = 1000;
/// Entries read of one folder, whatever they are.
const MAX_ENTRIES: usize = 10_000;
const MAX_MANIFEST: u64 = 1 << 20;
const MAX_LIST: u64 = 4 << 20;
/// An extension that wants more than this counts as one whose permissions cannot be read.
const MAX_PERMISSIONS: usize = 1000;
const MAX_PERMISSION_TEXT: usize = 32 << 10;
/// Bytes read in one scan, and permission text kept for one profile. Past them it is unknown.
const MAX_SCAN: u64 = 32 << 20;
const MAX_PROFILE_TEXT: usize = 1 << 20;
/// The `src` in `baseline` that lists the profiles.
const PROFILES: &str = "ext-profiles";
/// Web sites named in one event.
const MAX_SITES: usize = 10;
/// Stands in the baseline for permissions that could not be read.
const UNKNOWN: &str = "?";

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// `<dir>\<profile>\Extensions\<id>\<version>\manifest.json`
    Chromium,
    /// The same, but there are several `<dir>\Opera ..`, and each can be a profile itself.
    Opera,
    /// `<dir>\<profile>\extensions.json`
    Firefox,
}

struct Root {
    browser: &'static str,
    dir: PathBuf,
    layout: Layout,
}

struct Profile {
    browser: &'static str,
    dir: PathBuf,
    /// Where `dir` has to end up: what is read elsewhere came through a link.
    real: PathBuf,
    firefox: bool,
}

/// The extension folders of every browser profile.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    vec![Box::new(Browsers {
        roots: roots(),
        watches: HashMap::new(),
        reads: Reads::default(),
    })]
}

fn roots() -> Vec<Root> {
    let (local, roaming) = (
        known_folder(&FOLDERID_LocalAppData),
        known_folder(&FOLDERID_RoamingAppData),
    );
    let root = |browser, base: &Option<PathBuf>, path, layout| {
        let dir = base.as_ref()?.join(path);
        Some(Root {
            browser,
            dir,
            layout,
        })
    };
    use Layout::*;
    [
        root("Chrome", &local, r"Google\Chrome\User Data", Chromium),
        root("Edge", &local, r"Microsoft\Edge\User Data", Chromium),
        root(
            "Brave",
            &local,
            r"BraveSoftware\Brave-Browser\User Data",
            Chromium,
        ),
        root("Vivaldi", &local, r"Vivaldi\User Data", Chromium),
        root("Helium", &local, r"imput\Helium\User Data", Chromium),
        root("Opera", &roaming, "Opera Software", Opera),
        root("Firefox", &roaming, r"Mozilla\Firefox\Profiles", Firefox),
        // Firefox from the Microsoft Store.
        root(
            "Firefox",
            &local,
            r"Packages\Mozilla.Firefox_n80bbvh6b1yt2\LocalCache\Roaming\Mozilla\Firefox\Profiles",
            Firefox,
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: Windows allocates the text, which is copied and then freed.
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = text.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(text.0.cast()));
        path
    }
}

windows::core::link!("ntdll.dll" "system" fn NtCreateFile(handle: *mut HANDLE, access: u32,
    attributes: *const Attributes, io: *mut IO_STATUS_BLOCK, size: *const i64, flags: u32,
    share: u32, disposition: u32, options: u32, ea: *const c_void, ea_len: u32) -> NTSTATUS);

/// `OBJECT_ATTRIBUTES`, which the crate has only with a feature that is off.
#[repr(C)]
struct Attributes {
    length: u32,
    root: HANDLE,
    name: *const UNICODE_STRING,
    attributes: u32,
    security: *const c_void,
    quality: *const c_void,
}

/// Opens to read, and fails where `File::open` would wait: any program can hold an oplock on a
/// file of its own for ever. Once this is open nobody can take one that makes a later open wait.
/// A link is opened itself.
fn open(path: &Path, folder: bool) -> std::io::Result<File> {
    open_sharing(path, folder, 7) // others may read, write and delete
}

/// `share` as in `CreateFileW`.
pub(crate) fn open_sharing(path: &Path, folder: bool, share: u32) -> std::io::Result<File> {
    let full: Vec<u16> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .collect();
    let text = |s: &str| s.encode_utf16().collect::<Vec<_>>();
    let rest = |start: &str| full.strip_prefix(text(start).as_slice());
    let mut wide = match (rest(r"\\?\"), rest(r"\\")) {
        (Some(rest), _) => [text(r"\??\"), rest.to_vec()].concat(),
        (None, Some(share)) => [text(r"\??\UNC\"), share.to_vec()].concat(),
        (None, None) => [text(r"\??\"), full.clone()].concat(),
    };
    let length = u16::try_from(wide.len() * 2).map_err(|_| Error::from(ErrorKind::Other))?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: PWSTR(wide.as_mut_ptr()),
    };
    let attributes = Attributes {
        length: size_of::<Attributes>() as u32,
        root: HANDLE::default(),
        name: &name,
        attributes: 0x40, // any case
        security: std::ptr::null(),
        quality: std::ptr::null(),
    };
    let mut handle = HANDLE::default();
    let mut io = IO_STATUS_BLOCK::default();
    // Synchronous, a folder or not one, complete if oplocked, open the link itself.
    let options = 0x20 | if folder { 1 } else { 0x40 } | 0x100 | 0x20_0000;
    // SAFETY: the name and attributes live until the call returns.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            0x10_0081, // wait on it, attributes, read or list
            &attributes,
            &mut io,
            std::ptr::null(),
            0,
            share,
            1, // only what is there
            options,
            std::ptr::null(),
            0,
        )
    };
    // SAFETY: opened just now where the status is no error.
    let file = (status.0 >= 0).then(|| unsafe { File::from_raw_handle(handle.0) });
    // Above 0: it is oplocked, and reading would wait.
    file.filter(|_| status.0 == 0)
        .ok_or_else(|| ErrorKind::Other.into())
}

/// Where an open file is, with all links resolved.
fn final_path(file: &File) -> Option<String> {
    let mut out = vec![0; 1 << 15];
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: the handle is open, and the buffer is as long as it says.
    let n = unsafe { GetFinalPathNameByHandleW(handle, &mut out, FILE_NAME_NORMALIZED) };
    String::from_utf16(out.get(..n as usize).filter(|p| !p.is_empty())?).ok()
}

/// Folders in `dir`. Links are none.
fn folders(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    // Listing waits as long as another program holds an oplock on the folder; not while we do.
    let _held = open(dir, true)?;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)?.take(MAX_ENTRIES) {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            out.push(entry.path());
        }
    }
    Ok(out)
}

fn is_folder(path: &Path) -> bool {
    symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(OsStr::new(""));
    clean(&name.to_string_lossy(), MAX_NAME)
}

fn profiles(roots: &[Root]) -> Vec<Profile> {
    let mut out = Vec::new();
    for root in roots {
        // Not through a link. `canonicalize` resolves those above it, which may be meant so.
        if !is_folder(&root.dir) {
            continue;
        }
        let Ok(real) = std::fs::canonicalize(&root.dir) else {
            continue;
        };
        let all = folders(&root.dir).unwrap_or_default();
        let mut add = |browser, dir: PathBuf| {
            let firefox = root.layout == Layout::Firefox;
            let name = name_of(&dir);
            // Guests cannot have extensions, and the system profile has no user.
            let used = !matches!(name.as_str(), "Guest Profile" | "System Profile")
                && (symlink_metadata(dir.join("Preferences")).is_ok_and(|m| m.is_file())
                    || is_folder(&dir.join("Extensions")));
            let below = dir.strip_prefix(&root.dir).map(|below| real.join(below));
            if let Some(real) = below.ok().filter(|_| firefox || used) {
                out.push(Profile {
                    browser,
                    dir,
                    real,
                    firefox,
                });
            }
        };
        for dir in all {
            if root.layout != Layout::Opera {
                add(root.browser, dir);
                continue;
            }
            let name = name_of(&dir);
            if name.starts_with("Opera") {
                let gx = name.contains("GX");
                let browser = if gx { "Opera GX" } else { root.browser };
                let below = folders(&dir).unwrap_or_default();
                add(browser, dir);
                below.into_iter().for_each(|dir| add(browser, dir));
            }
        }
    }
    out.truncate(MAX_PROFILES);
    out
}

impl Profile {
    /// The folder to watch. The profile itself as long as it has no folder for extensions.
    fn watched(&self) -> (PathBuf, bool, FILE_NOTIFY_CHANGE) {
        let dir = self.dir.join("Extensions");
        if !is_folder(&dir) {
            (self.dir.clone(), false, FILE_NOTIFY_CHANGE_DIR_NAME)
        } else if self.firefox {
            let what = FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_FILE_NAME;
            (dir, false, what)
        } else {
            (dir, true, FILE_NOTIFY_CHANGE_DIR_NAME)
        }
    }

    /// The name of this profile in `baseline`. The path has the name of the user in it.
    fn src(&self) -> String {
        format!("ext:{}", self.dir.display())
    }
}

/// Signals when names below a folder change. It can be deleted all the same, but as long as it is
/// watched the folders above it cannot be renamed.
struct FolderWatch(HANDLE);

impl Drop for FolderWatch {
    fn drop(&mut self) {
        // SAFETY: opened by `FindFirstChangeNotificationW` and closed only here.
        let _ = unsafe { FindCloseChangeNotification(self.0) };
    }
}

impl FolderWatch {
    fn new(dir: &Path, below: bool, what: FILE_NOTIFY_CHANGE) -> Option<FolderWatch> {
        // It opens the folder too, which an oplock could make wait.
        let _held = open(dir, true).ok()?;
        let dir = HSTRING::from(dir);
        // SAFETY: the path lives until the call returns.
        let handle = unsafe { FindFirstChangeNotificationW(PCWSTR(dir.as_ptr()), below, what) };
        handle.ok().map(FolderWatch)
    }

    /// False if the folder is gone.
    fn again(&self) -> bool {
        // SAFETY: the handle is open as long as `self`.
        unsafe {
            WaitForSingleObject(self.0, 0) != WAIT_OBJECT_0
                || FindNextChangeNotification(self.0).is_ok()
        }
    }
}

struct Browsers {
    roots: Vec<Root>,
    watches: HashMap<PathBuf, FolderWatch>,
    reads: Reads,
}

#[derive(Default)]
struct Reads {
    /// Bytes read in this scan.
    bytes: u64,
    /// Broken files, with the time and size they had: not read again until those change.
    broken: HashMap<PathBuf, (Option<SystemTime>, u64)>,
}

/// Removes what is kept of profiles that are gone for good. One that is only out of reach keeps
/// it; one that comes back after it was removed is silent, as a new one.
fn forget_gone(ctx: &mut Ctx, profiles: &[Profile]) {
    let now = profiles.iter().map(|p| (p.src(), ".".into())).collect();
    // Two scans 10 seconds apart did not find these.
    for (src, value) in ctx.diff(PROFILES, now).removed {
        let dir = Path::new(src.strip_prefix("ext:").unwrap_or(&src));
        match symlink_metadata(dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => ctx.forget(&src),
            _ => ctx.set(PROFILES, &src, value),
        }
    }
}

impl Source for Browsers {
    /// A browser unpacks an extension within seconds.
    const SETTLE: Duration = Duration::from_secs(10);

    fn arm(&mut self) -> Vec<HANDLE> {
        let mut old = std::mem::take(&mut self.watches);
        for profile in profiles(&self.roots) {
            let (dir, below, what) = profile.watched();
            let watch = old.remove(&dir).filter(FolderWatch::again);
            if let Some(watch) = watch.or_else(|| FolderWatch::new(&dir, below, what)) {
                self.watches.insert(dir, watch);
            }
        }
        self.watches.values().map(|w| w.0).collect()
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs() as i64);
        let (mut added, mut more) = (Vec::new(), Vec::new());
        self.reads.bytes = 0;
        let all = profiles(&self.roots);
        forget_gone(ctx, &all);
        for profile in all {
            // A profile that cannot be read must not hold up the others: nothing has changed in
            // it, and the next signal or hour tries again.
            if let Some(found) = profile.extensions(ctx, &mut self.reads) {
                compare(ctx, &profile, found, now, &mut added, &mut more);
            }
        }
        let title = |evs: &[Event]| format!("{} extensions", evs.len());
        let titles = [title(&added), title(&more)];
        let mut evs = few(added, &titles[0]);
        evs.extend(few(more, &titles[1]));
        Ok(evs)
    }
}

/// Turns what is new since the last scan into events.
fn compare(
    ctx: &mut Ctx,
    profile: &Profile,
    mut found: Vec<Found>,
    now: i64,
    added: &mut Vec<Event>,
    more: &mut Vec<Event>,
) {
    let src = profile.src();
    // Known ones first: past the limit it is new ones whose permissions are not kept.
    found.sort_by_cached_key(|f| ctx.get(&src, &f.id).is_none());
    let mut text = 0;
    for f in &mut found {
        text += f.value.len();
        if text > MAX_PROFILE_TEXT {
            let (stamp, version, _) = parts(&f.value);
            f.value = value(stamp, version, None);
        }
    }
    let mut names: HashMap<_, _> = found
        .iter()
        .map(|f| (f.id.clone(), f.name.clone()))
        .collect();
    let diff = ctx.diff(&src, found.into_iter().map(|f| (f.id, f.value)).collect());
    let mut event = |kind, id: &str, version: &str, lines: Vec<String>| {
        let name = clean(&names.remove(id).unwrap_or_default(), MAX_NAME);
        let head = format!(
            "Browser: {}\nProfile: {}\nVersion: {version}\n",
            profile.browser,
            name_of(&profile.dir)
        );
        Event {
            t: now,
            until: now,
            kind,
            who: Who::Nobody,
            key: format!("{src}\\{id}"),
            subject: if name.is_empty() { id.into() } else { name },
            detail: head + &lines.join("\n"),
            n: 1,
        }
    };
    let nothing = BTreeSet::new();
    for (id, new) in diff.added {
        let (_, version, perms) = parts(&new);
        let lines = match perms.map(|p| new_asks("May", &asks(p), &nothing)) {
            None => vec!["Permissions: could not be read".into()],
            Some(lines) if lines.is_empty() => {
                vec!["Permissions: none the browser warns about".into()]
            }
            Some(lines) => lines,
        };
        added.push(event(Kind::ExtAdded, &id, version, lines));
    }
    for (id, was, is) in diff.changed {
        let (stamp, version, is) = parts(&is);
        let (was_stamp, _, was_perms) = parts(&was);
        let Some(is) = is else {
            // What it could do before stays, until it can be read again.
            if newest(stamp) == newest(was_stamp) {
                ctx.set(&src, &id, was);
                continue;
            }
            // The `!` has it read again, and is no version folder.
            let kept = was_perms.map(|p| p.into_iter().map(str::to_owned).collect());
            ctx.set(
                &src,
                &id,
                value(&format!("!{stamp}"), version, kept.as_ref()),
            );
            let lines = vec!["Permissions: could not be read".into()];
            more.push(event(Kind::ExtPermissions, &id, version, lines));
            continue;
        };
        // What was not known before cannot be called new.
        let Some(was) = was_perms else {
            continue;
        };
        let lines = new_asks("New", &asks(is), &asks(was));
        if !lines.is_empty() {
            more.push(event(Kind::ExtPermissions, &id, version, lines));
        }
    }
}

/// An extension of one profile. `value` goes into the baseline: a line with the names of the
/// version folders, one with the version, then one for each permission or `UNKNOWN`.
struct Found {
    id: String,
    name: String,
    value: String,
}

fn value(stamp: &str, version: &str, perms: Option<&BTreeSet<String>>) -> String {
    let mut out = format!("{stamp}\n{version}");
    let unknown = BTreeSet::from([UNKNOWN.to_owned()]);
    for p in perms.unwrap_or(&unknown) {
        out.push('\n');
        out.push_str(p);
    }
    out
}

/// The newest version folder in a stamp.
fn newest(stamp: &str) -> &str {
    let all = stamp.trim_start_matches('!');
    all.split('|').next().unwrap_or(all)
}

/// `1.10.2_0` as numbers, to find the newest.
fn numbers(version: &str) -> Vec<u64> {
    let all = version.split(['.', '_']);
    all.map(|n| n.parse().unwrap_or(0)).collect()
}

/// Stamp, version and permissions of a `value`.
fn parts(value: &str) -> (&str, &str, Option<Vec<&str>>) {
    let mut lines = value.split('\n');
    let mut next = || lines.next().unwrap_or("");
    let (stamp, version) = (next(), next());
    let perms: Vec<_> = lines.collect();
    (stamp, version, (perms != [UNKNOWN]).then_some(perms))
}

impl Profile {
    /// `None`: that cannot be told now.
    fn extensions(&self, ctx: &Ctx, reads: &mut Reads) -> Option<Vec<Found>> {
        if self.firefox {
            return match self.read(reads, "extensions.json", MAX_LIST, firefox) {
                Ok(found) => Some(found),
                // A new profile has no list yet.
                Err(ErrorKind::NotFound) if is_folder(&self.dir) => Some(Vec::new()),
                Err(_) => None,
            };
        }
        let dir = self.dir.join("Extensions");
        let ids = match symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => folders(&dir).ok()?,
            Err(e) if e.kind() == ErrorKind::NotFound && is_folder(&self.dir) => Vec::new(),
            _ => return None,
        };
        let src = self.src();
        let mut out = Vec::new();
        // Other folders are for files on their way.
        let is_id = |id: &str| id.len() == 32 && id.bytes().all(|b| matches!(b, b'a'..=b'p'));
        let mut ids: Vec<_> = ids.iter().map(|dir| (name_of(dir), dir)).collect();
        ids.retain(|(id, _)| is_id(id));
        // Past the limit new ones are left out, and not what is known.
        ids.sort_by_key(|(id, _)| ctx.get(&src, id).is_none());
        for (id, dir) in ids.into_iter().take(MAX_EXTENSIONS) {
            let old = ctx.get(&src, &id).map(str::to_owned);
            let same = |value| (String::new(), value);
            let versions = folders(dir).map(|dirs| {
                let mut all: Vec<_> = dirs.iter().map(|dir| name_of(dir)).collect();
                all.sort_by_cached_key(|v| Reverse(numbers(v)));
                all.truncate(20);
                all
            });
            let (name, value) = match (versions, old) {
                (Err(_), Some(old)) => same(old),
                (Err(_), None) => continue,
                (Ok(versions), old) => {
                    let Some(newest) = versions.first() else {
                        continue; // removed, or being changed right now
                    };
                    let stamp = versions.join("|");
                    let known = |v: &String| {
                        let (was, _, perms) = parts(v);
                        was == stamp && perms.is_some()
                    };
                    if old.as_ref().is_some_and(known) {
                        same(old.unwrap_or_default())
                    } else if let Some(m) = self.manifest(reads, &id, newest) {
                        let version = clean(&m.version, 64);
                        (m.name, value(&stamp, &version, m.perms.as_ref()))
                    } else {
                        // What it may do is not known now. `compare` keeps what was.
                        let version = newest.split('_').next().unwrap_or(newest);
                        same(value(&stamp, version, None))
                    }
                }
            };
            out.push(Found { id, name, value });
        }
        Some(out)
    }

    fn manifest(&self, reads: &mut Reads, id: &str, version: &str) -> Option<Manifest> {
        let dir = format!(r"Extensions\{id}\{version}");
        let path = format!(r"{dir}\manifest.json");
        let mut m = self.read(reads, &path, MAX_MANIFEST, manifest).ok()?;
        if let Some(key) = m
            .name
            .strip_prefix("__MSG_")
            .and_then(|n| n.strip_suffix("__"))
        {
            // It becomes part of a path.
            let fine = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            let ok = !m.locale.is_empty() && m.locale.len() <= 32 && m.locale.bytes().all(fine);
            let path = format!(r"{dir}\_locales\{}\messages.json", m.locale);
            let parse = |t: &[u8]| message(t, key);
            let text = ok.then(|| self.read(reads, &path, MAX_MANIFEST, parse).ok());
            m.name = text.flatten().unwrap_or_default();
        }
        // Up to 1 MB as written, and held for each extension.
        m.name = clean(&m.name, MAX_NAME);
        Some(m)
    }

    /// Reads and parses a file below the profile, through no link, without waiting and at most
    /// `max` bytes.
    fn read<T>(
        &self,
        reads: &mut Reads,
        path: &str,
        max: u64,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> std::result::Result<T, ErrorKind> {
        let mut at = self.dir.clone();
        let mut meta = None;
        for part in path.split('\\') {
            at.push(part);
            let m = symlink_metadata(&at).map_err(|e| e.kind())?;
            if m.is_symlink() {
                return Err(ErrorKind::Other);
            }
            meta = Some(m);
        }
        let meta = meta.filter(|m| m.is_file()).ok_or(ErrorKind::Other)?;
        let stamp = (meta.modified().ok(), meta.len());
        if reads.broken.get(&at) == Some(&stamp)
            || meta.len() > max
            || reads.bytes + meta.len() > MAX_SCAN
        {
            return Err(ErrorKind::Other);
        }
        let file = open(&at, false).map_err(|e| e.kind())?;
        // A part of the path can have become a link since it was looked at.
        let want = self.real.join(path);
        let there = final_path(&file);
        // SAFETY: the handle is open.
        let kind = unsafe { GetFileType(HANDLE(file.as_raw_handle())) };
        if kind != FILE_TYPE_DISK
            || !file.metadata().is_ok_and(|m| m.is_file())
            || there.map(|p| p.to_lowercase()) != want.to_str().map(str::to_lowercase)
        {
            return Err(ErrorKind::Other);
        }
        let mut out = Vec::new();
        file.take(max + 1)
            .read_to_end(&mut out)
            .map_err(|e| e.kind())?;
        reads.bytes += out.len() as u64;
        if out.len() as u64 > max {
            return Err(ErrorKind::Other);
        }
        let parsed = parse(&out);
        if parsed.is_none() {
            if reads.broken.len() >= 10_000 {
                reads.broken.clear();
            }
            reads.broken.insert(at, stamp);
        }
        parsed.ok_or(ErrorKind::Other)
    }
}

#[derive(Default)]
struct Manifest {
    name: String,
    version: String,
    locale: String,
    /// `None`: too many.
    perms: Option<BTreeSet<String>>,
}

/// `None`: not the JSON of an extension.
fn manifest(text: &[u8]) -> Option<Manifest> {
    let mut m = Manifest::default();
    let mut perms = Vec::new();
    whole(text, |key, j| {
        match key {
            "name" => m.name = j.text()?,
            "version" => m.version = j.text()?,
            "default_locale" => m.locale = j.text()?,
            "permissions" | "host_permissions" => j.strings(&mut perms)?,
            "content_scripts" => j.array(|j| {
                j.object(|key, j| match key {
                    "matches" => j.strings(&mut perms),
                    _ => j.skip(),
                })
            })?,
            "devtools_page" => {
                perms.push(DEVTOOLS.into());
                j.skip()?;
            }
            "chrome_url_overrides" | "chrome_settings_overrides" => j.object(|key, j| {
                if OVERRIDES.contains(&key) {
                    perms.push(format!("override.{key}"));
                }
                j.skip()
            })?,
            _ => j.skip()?,
        }
        Some(())
    })?;
    m.perms = permissions(&perms);
    Some(m)
}

/// The text of a message of `_locales`. Their names have no upper and lower case.
fn message(text: &[u8], name: &str) -> Option<String> {
    let mut out = None;
    whole(text, |key, j| {
        if !key.eq_ignore_ascii_case(name) {
            return j.skip();
        }
        j.object(|key, j| {
            if key != "message" {
                return j.skip();
            }
            out = Some(j.text()?);
            Some(())
        })
    })?;
    out
}

/// The extensions in Firefox's `extensions.json` that did not come with it.
fn firefox(text: &[u8]) -> Option<Vec<Found>> {
    let mut out = Vec::new();
    let mut listed = false;
    whole(text, |key, j| {
        if key != "addons" {
            return j.skip();
        }
        listed = true;
        j.array(|j| {
            let (mut id, mut kind, mut place) = Default::default();
            let mut m = Manifest::default();
            let mut perms = Vec::new();
            j.object(|key, j| {
                match key {
                    "id" => id = clean(&j.text()?, MAX_NAME),
                    "type" => kind = j.text()?,
                    "location" => place = j.text()?,
                    "version" => m.version = clean(&j.text()?, 64),
                    "defaultLocale" => j.object(|key, j| match key {
                        "name" => j.text().map(|name| m.name = name),
                        _ => j.skip(),
                    })?,
                    "userPermissions" => j.object(|key, j| match key {
                        "permissions" | "origins" => j.strings(&mut perms),
                        _ => j.skip(),
                    })?,
                    _ => j.skip()?,
                }
                Some(())
            })?;
            let own = place.starts_with("app-system") || place.starts_with("app-builtin");
            if kind == "extension" && !own && !id.is_empty() && out.len() < MAX_EXTENSIONS {
                for p in &mut perms {
                    if FIREFOX_ONLY.contains(&p.as_str()) {
                        p.insert_str(0, "firefox.");
                    }
                }
                let value = value(&m.version, &m.version, permissions(&perms).as_ref());
                out.push(Found {
                    id,
                    name: clean(&m.name, MAX_NAME),
                    value,
                });
            }
            Some(())
        })
    })?;
    listed.then_some(out)
}

/// Permissions as they are kept: web addresses only as `//host`, and `//*` for all of them.
/// `None`: more than anybody needs.
fn permissions(raw: &[String]) -> Option<BTreeSet<String>> {
    let one = |p: &String| {
        if p == "<all_urls>" {
            return Some("//*".into());
        }
        let Some((scheme, rest)) = p.split_once("://") else {
            return Some(clean(p, MAX_NAME)).filter(|p| !p.is_empty() && p != UNKNOWN);
        };
        if !["*", "http", "https", "ws", "wss", "ftp"].contains(&scheme) {
            return None; // pages of the browser, and files, which the user has to allow by hand
        }
        let host = clean(&rest.split('/').next()?.to_lowercase(), 255);
        // Also `*.com`, as in the browsers.
        let all = host
            .strip_prefix('*')
            .is_some_and(|h| !h.trim_start_matches('.').contains('.'));
        Some(if all {
            "//*".into()
        } else {
            format!("//{host}")
        })
    };
    let mut all: BTreeSet<String> = raw.iter().filter_map(one).collect();
    if all.contains("//*") {
        all.retain(|p| p == "//*" || !p.starts_with("//"));
    }
    let size: usize = all.iter().map(String::len).sum();
    (all.len() <= MAX_PERMISSIONS && size <= MAX_PERMISSION_TEXT).then_some(all)
}

const ALL: &str = "Read and change everything on all websites";
const HISTORY: &str = "Read your browsing history";
const HISTORY_CHANGE: &str = "Read and change your browsing history";
const OFTEN: &str = "See which websites you visit most";
const ICONS: &str = "Read the icons of the websites you visit";
const CLOSED: &str = "See tabs you closed recently";
const BLOCK: &str = "Block content on any page";
const DEVTOOLS: &str = "override.devtools";
const OVERRIDES: [&str; 4] = ["newtab", "homepage", "search_provider", "startup_pages"];
/// Firefox asks for these, the others do not.
const FIREFOX_ONLY: [&str; 3] = ["browsingData", "sessions", "userScripts"];

/// What the browsers ask the user about, in our words. From Chromium's
/// `chrome_permission_message_rules.cc` and the lists of permissions of Chrome and Firefox.
const ASKS: [(&str, &str); 51] = [
    ("//*", ALL),
    (DEVTOOLS, ALL),
    ("pageCapture", ALL),
    ("proxy", ALL),
    ("tabCapture", ALL),
    ("webAuthenticationProxy", ALL),
    (
        "debugger",
        "Control other pages and extensions like a developer tool",
    ),
    ("history", HISTORY_CHANGE),
    ("tabs", HISTORY),
    ("webNavigation", HISTORY),
    ("declarativeNetRequestFeedback", HISTORY),
    ("processes", HISTORY),
    ("topSites", OFTEN),
    ("favicon", ICONS),
    ("firefox.sessions", CLOSED),
    ("declarativeNetRequest", BLOCK),
    ("declarativeWebRequest", BLOCK),
    ("override.newtab", "Replace the new tab page"),
    ("override.homepage", "Change your home page"),
    ("override.search_provider", "Change your search engine"),
    (
        "override.startup_pages",
        "Change the pages the browser starts with",
    ),
    (
        "accessibilityFeatures.modify",
        "Change your accessibility settings",
    ),
    (
        "accessibilityFeatures.read",
        "Read your accessibility settings",
    ),
    ("audioCapture", "Use your microphone"),
    ("videoCapture", "Use your camera"),
    ("bookmarks", "Read and change your bookmarks"),
    ("browserSettings", "Read and change browser settings"),
    ("clipboardRead", "Read what you copy"),
    ("clipboardWrite", "Change what you copy and paste"),
    (
        "contentSettings",
        "Change what websites may use, such as cookies and the camera",
    ),
    ("desktopCapture", "See what is on your screen"),
    (
        "devtools",
        "Reach your data in open tabs through developer tools",
    ),
    ("downloads", "Manage your downloads"),
    ("downloads.open", "Open downloaded files"),
    ("downloads.ui", "Manage your downloads"),
    ("find", "Read the text of all open tabs"),
    (
        "firefox.browsingData",
        "Clear your history, cookies and other browsing data",
    ),
    ("firefox.userScripts", "Run scripts of others on websites"),
    ("geolocation", "See where you are"),
    ("identity.email", "See your email address"),
    ("management", "Manage your apps, extensions and themes"),
    ("nativeMessaging", "Talk to other programs on this PC"),
    ("notifications", "Show notifications"),
    ("pkcs11", "Use security devices and certificates"),
    ("privacy", "Change your privacy settings"),
    ("readingList", "Read and change your reading list"),
    ("syncFileSystem", "Store files in your online account"),
    ("system.storage", "See and eject storage devices"),
    ("tabGroups", "See and manage your tab groups"),
    ("tabHide", "Hide and show tabs"),
    ("ttsEngine", "Read all text that is spoken aloud"),
];

/// What the browsers give without a question. Anything in neither list is shown by its name.
const QUIET: [&str; 57] = [
    "activeTab",
    "alarms",
    "audio",
    "background",
    "browsingData",
    "captivePortal",
    "certificateProvider",
    "contextMenus",
    "contextualIdentities",
    "cookies",
    "declarativeContent",
    "declarativeNetRequestWithHostAccess",
    "dns",
    "documentScan",
    "enterprise.deviceAttributes",
    "enterprise.hardwarePlatform",
    "enterprise.networkingAttributes",
    "enterprise.platformKeys",
    "fileBrowserHandler",
    "fileSystemProvider",
    "fontSettings",
    "gcm",
    "identity",
    "idle",
    "loginState",
    "menus",
    "menus.overrideContext",
    "mozillaAddons",
    "normandyAddonStudy",
    "offscreen",
    "platformKeys",
    "power",
    "printerProvider",
    "printing",
    "printingMetrics",
    "publicSuffix",
    "runtime",
    "scripting",
    "search",
    "sessions",
    "sidePanel",
    "storage",
    "system.cpu",
    "system.display",
    "system.memory",
    "telemetry",
    "theme",
    "tts",
    "unlimitedStorage",
    "userScripts",
    "vpnProvider",
    "wallpaper",
    "webRequest",
    "webRequestAuthProvider",
    "webRequestBlocking",
    "webRequestFilterResponse",
    "webRequestFilterResponse.serviceWorkerScript",
];

/// What the browser would ask for: texts, and `//host` for a website.
fn asks<'a>(perms: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    let one = |p: &str| match ASKS.iter().find(|(name, _)| *name == p) {
        Some((_, text)) => Some((*text).to_owned()),
        None if p.starts_with("//") => Some(p.to_owned()),
        None if QUIET.contains(&p) => None,
        None => Some(format!("Use \"{p}\"")),
    };
    perms.into_iter().filter_map(one).collect()
}

/// True if something else in `by` says as much as `ask` or more. A browser does not ask then.
fn covered(ask: &str, by: &BTreeSet<String>) -> bool {
    let has = |s: &str| by.contains(s);
    if let Some(host) = ask.strip_prefix("//") {
        let host = host.trim_start_matches("*.");
        // `*.example.com` is also `example.com`.
        return has(ALL)
            || by.iter().filter(|b| *b != ask).any(|b| {
                b.strip_prefix("//*.").is_some_and(|d| {
                    host == d || host.strip_suffix(d).is_some_and(|h| h.ends_with('.'))
                })
            });
    }
    match ask {
        BLOCK => has(ALL),
        HISTORY => has(ALL) || has(HISTORY_CHANGE),
        OFTEN | ICONS | CLOSED => has(ALL) || has(HISTORY_CHANGE) || has(HISTORY),
        _ => false,
    }
}

/// A line for each thing in `is` that `was` did not allow yet.
fn new_asks(label: &str, is: &BTreeSet<String>, was: &BTreeSet<String>) -> Vec<String> {
    let new = is
        .iter()
        .filter(|a| !was.contains(*a) && !covered(a, was) && !covered(a, is));
    let (sites, texts): (Vec<_>, Vec<_>) = new.partition(|a| a.starts_with("//"));
    let mut out: Vec<_> = texts.iter().map(|t| format!("{label}: {t}")).collect();
    let site = |s: &&String| match s.strip_prefix("//*.") {
        Some(host) => format!("{label}: Read and change your data on all of {host}"),
        None => format!("{label}: Read and change your data on {}", &s[2..]),
    };
    out.extend(sites.iter().take(MAX_SITES).map(site));
    if sites.len() > MAX_SITES {
        let n = sites.len() - MAX_SITES;
        out.push(format!("{label}: The same on {n} more websites"));
    }
    out
}

/// Reads JSON from front to back. It keeps nothing and never goes deeper than its caller, so no
/// file can fill the memory or the stack. `None`: broken.
struct Json<'a> {
    b: &'a [u8],
    i: usize,
}

/// The entries of the object that `text` has to be.
fn whole(text: &[u8], f: impl FnMut(&str, &mut Json) -> Option<()>) -> Option<()> {
    let b = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
    let mut j = Json { b, i: 0 };
    if j.peek()? != b'{' {
        return None;
    }
    j.object(f)?;
    j.peek().is_none().then_some(())
}

impl Json<'_> {
    /// The next byte that is neither space nor in a comment, which browsers allow.
    fn peek(&mut self) -> Option<u8> {
        loop {
            let rest = self.b.get(self.i..)?;
            let end = |mark: &[u8]| rest.windows(mark.len()).position(|w| w == mark);
            match rest {
                [b' ' | b'\t' | b'\r' | b'\n', ..] => self.i += 1,
                [b'/', b'/', ..] => self.i += end(b"\n").unwrap_or(rest.len()),
                [b'/', b'*', ..] => self.i += end(b"*/")? + 2,
                _ => return rest.first().copied(),
            }
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.peek()? == c).then(|| self.i += 1)
    }

    /// What is between the quotes, as it is written.
    fn quoted(&mut self) -> Option<&[u8]> {
        self.eat(b'"')?;
        let from = self.i;
        loop {
            match self.b.get(self.i)? {
                b'"' => break,
                b'\\' => self.i += 2,
                _ => self.i += 1,
            }
        }
        self.i += 1;
        self.b.get(from..self.i - 1)
    }

    fn string(&mut self) -> Option<String> {
        let text = String::from_utf8_lossy(self.quoted()?);
        let mut out = Vec::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            let c = match c {
                '\\' => match chars.next()? {
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        out.push(u16::from_str_radix(&hex, 16).ok()?);
                        continue;
                    }
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'b' | 'f' => ' ',
                    c => c,
                },
                c => c,
            };
            out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        }
        Some(String::from_utf16_lossy(&out))
    }

    /// A string. Empty if it is anything else.
    fn text(&mut self) -> Option<String> {
        if self.peek()? == b'"' {
            return self.string();
        }
        self.skip().map(|()| String::new())
    }

    fn skip(&mut self) -> Option<()> {
        let mut depth = 0;
        loop {
            match self.peek()? {
                b'"' => {
                    self.quoted()?;
                }
                b'{' | b'[' => {
                    self.i += 1;
                    depth += 1;
                }
                b'}' | b']' if depth > 0 => {
                    self.i += 1;
                    depth -= 1;
                }
                b',' | b':' if depth > 0 => self.i += 1,
                _ => {
                    let rest = &self.b[self.i..];
                    let word = |b: &&u8| b.is_ascii_alphanumeric() || b"+-.".contains(b);
                    let n = rest.iter().take_while(word).count();
                    self.i += n;
                    if n == 0 {
                        return None;
                    }
                }
            }
            if depth == 0 {
                return Some(());
            }
        }
    }

    /// `f` has to read the value of each key. Anything but an object counts as an empty one.
    fn object(&mut self, mut f: impl FnMut(&str, &mut Self) -> Option<()>) -> Option<()> {
        self.each(b'{', b'}', |j| {
            let key = j.string()?;
            j.eat(b':')?;
            f(&key, j)
        })
    }

    /// `f` has to read each item. Anything but an array counts as an empty one.
    fn array(&mut self, f: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        self.each(b'[', b']', f)
    }

    fn each(
        &mut self,
        open: u8,
        close: u8,
        mut f: impl FnMut(&mut Self) -> Option<()>,
    ) -> Option<()> {
        if self.peek()? != open {
            return self.skip();
        }
        self.i += 1;
        if self.peek()? == close {
            self.i += 1;
            return Some(());
        }
        loop {
            f(self)?;
            let next = self.peek()?;
            self.i += 1;
            if next == close {
                return Some(());
            }
            if next != b',' {
                return None;
            }
        }
    }

    /// Adds the strings of an array, and the keys of objects in it: some permissions are written
    /// as `{"name": [..]}`.
    fn strings(&mut self, out: &mut Vec<String>) -> Option<()> {
        self.array(|j| {
            if j.peek()? == b'"' {
                out.push(j.string()?);
                return Some(());
            }
            j.object(|key, j| {
                out.push(key.to_owned());
                j.skip()
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::watch::Diff;
    use crate::recorder::{in_child, test_dir};
    use std::fs::{create_dir_all, remove_dir_all, rename, write};
    use std::time::Instant;

    /// A made-up ID: 32 letters from a to p.
    fn id(n: usize) -> String {
        let letter = |i: usize| char::from(b'a' + ((n >> (4 * i)) & 15) as u8);
        (0..32)
            .map(|i| if i < 8 { letter(i) } else { 'a' })
            .collect()
    }

    struct Fake {
        base: PathBuf,
        browsers: Browsers,
        ctx: Ctx,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = remove_dir_all(&self.base);
        }
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let base = test_dir(name);
            let root = |browser, path, layout| Root {
                browser,
                dir: base.join(path),
                layout,
            };
            let roots = vec![
                root("Chrome", "Chrome/User Data", Layout::Chromium),
                root("Opera", "Opera Software", Layout::Opera),
                root("Firefox", "Firefox/Profiles", Layout::Firefox),
            ];
            create_dir_all(base.join("Chrome/User Data/Default/Extensions")).unwrap();
            let (watches, reads) = Default::default();
            Fake {
                base,
                browsers: Browsers {
                    roots,
                    watches,
                    reads,
                },
                ctx: Ctx::default(),
            }
        }

        fn profile(&self) -> PathBuf {
            self.base.join("Chrome/User Data/Default")
        }

        fn add(&self, n: usize, version: &str, manifest: &str) -> PathBuf {
            let dir = self.profile().join("Extensions").join(id(n));
            let dir = dir.join(format!("{version}_0"));
            create_dir_all(&dir).unwrap();
            write(dir.join("manifest.json"), manifest).unwrap();
            dir
        }

        fn scan(&mut self) -> Vec<Event> {
            self.browsers.scan(&mut self.ctx).unwrap()
        }

        /// Kind, subject and detail of what is new.
        fn news(&mut self) -> Vec<(Kind, String, String)> {
            let evs = self.scan().into_iter();
            evs.map(|e| (e.kind, e.subject, e.detail)).collect()
        }
    }

    fn json(name: &str, version: &str, perms: &str) -> String {
        format!(r#"{{"name":"{name}","version":"{version}","permissions":[{perms}]}}"#)
    }

    #[test]
    fn added_updated_and_asking_for_more() {
        let mut f = Fake::new("ext");
        f.add(1, "1.9", &json("One", "1.9", r#""storage","tabs""#));
        assert!(f.scan().is_empty(), "the first run is silent");
        f.add(
            2,
            "3.0",
            &json(
                "Two",
                "3.0",
                r#""tabs","history","cookies","*://*.a.org/*""#,
            ),
        );
        let news = f.news();
        assert_eq!(
            (news.len(), news[0].0, news[0].1.as_str()),
            (1, Kind::ExtAdded, "Two")
        );
        assert_eq!(
            news[0].2,
            "Browser: Chrome\nProfile: Default\nVersion: 3.0\n\
             May: Read and change your browsing history\n\
             May: Read and change your data on all of a.org"
        );
        assert!(f.scan().is_empty());

        // An update with the same permissions, and one the browser does not ask about. Both
        // versions stay for a while, and 1.10 is newer than 1.9.
        let new = f.add(
            1,
            "1.10",
            &json("One", "1.10", r#""alarms","tabs","topSites""#),
        );
        assert!(f.scan().is_empty());
        remove_dir_all(new.with_file_name("1.9_0")).unwrap();
        assert!(f.scan().is_empty());
        // Fewer, then again as many.
        f.add(1, "1.11", &json("One", "1.11", ""));
        assert!(f.scan().is_empty());
        let more = r#""tabs","bookmarks","https://b.org/x","scripting""#;
        f.add(1, "1.12", &json("One", "1.12", more));
        let news = f.news();
        assert_eq!(
            (news.len(), news[0].0, news[0].1.as_str()),
            (1, Kind::ExtPermissions, "One")
        );
        assert_eq!(
            news[0].2.lines().skip(2).collect::<Vec<_>>(),
            [
                "Version: 1.12",
                "New: Read and change your bookmarks",
                "New: Read your browsing history",
                "New: Read and change your data on b.org"
            ]
        );

        // The folder is replaced: gone in one scan, back in the next.
        let dir = f.profile().join("Extensions").join(id(1));
        remove_dir_all(&dir).unwrap();
        assert!(f.scan().is_empty());
        f.ctx.now += Duration::from_secs(9);
        f.add(1, "2.0", &json("One", "2.0", more));
        assert!(f.scan().is_empty());
        // Removed for good, and that is no event. Then it is new again.
        remove_dir_all(&dir).unwrap();
        assert!(f.scan().is_empty());
        f.ctx.now += Duration::from_secs(10);
        assert!(f.scan().is_empty());
        f.add(1, "2.0", &json("One", "2.0", more));
        assert_eq!(f.news()[0].0, Kind::ExtAdded);
    }

    // In a process of its own: other tests count the handles of this one, and this takes long.
    #[test]
    fn many_at_once() {
        in_child("events::browsers::tests::many_at_once_are_one_event");
    }

    #[test]
    #[ignore] // run by the test above
    fn many_at_once_are_one_event() {
        let mut f = Fake::new("ext-many");
        assert!(f.scan().is_empty());
        for n in 0..300 {
            f.add(n, "1", &json(&format!("e{n}"), "1", ""));
        }
        let evs = f.scan();
        assert_eq!(
            (evs.len(), evs[0].n, evs[0].subject.as_str()),
            (1, 300, "300 extensions")
        );
        for n in 0..7 {
            f.add(n, "2", &json(&format!("e{n}"), "2", r#""tabs""#));
        }
        let evs = f.scan();
        assert_eq!(
            (evs.len(), evs[0].n, evs[0].kind),
            (1, 7, Kind::ExtPermissions)
        );
        // Past the limit nothing is read, and nothing is reported in circles.
        for n in 300..MAX_EXTENSIONS + 50 {
            create_dir_all(f.profile().join("Extensions").join(id(n)).join("1_0")).unwrap();
        }
        assert_eq!(f.scan()[0].n, MAX_EXTENSIONS as u32 - 300);
        assert!(f.scan().is_empty());
    }

    #[test]
    fn a_profile_or_browser_that_comes_later() {
        let mut f = Fake::new("ext-later");
        remove_dir_all(f.profile().join("Extensions")).unwrap();
        write(f.profile().join("Preferences"), "{}").unwrap();
        assert!(f.scan().is_empty());
        // The first extension of a profile that was known without any.
        f.add(1, "1", &json("One", "1", ""));
        let news = f.news();
        assert_eq!(news[0].1, "One");
        assert!(news[0]
            .2
            .ends_with("Permissions: none the browser warns about"));
        // New profiles are silent at first, each for itself; so is a browser.
        let second = f.base.join("Chrome/User Data/Profile 1");
        let opera = f.base.join("Opera Software/Opera GX Stable");
        let copy = |to: &Path, n: usize| {
            let dir = to.join("Extensions").join(id(n)).join("1_0");
            create_dir_all(&dir).unwrap();
            write(dir.join("manifest.json"), json("Same", "1", "")).unwrap();
        };
        copy(&second, 1);
        copy(&opera, 1);
        copy(&opera.join("Default"), 1);
        assert!(f.scan().is_empty());
        copy(&second, 2);
        copy(&opera, 2);
        copy(&opera.join("Default"), 2);
        let evs = f.scan();
        let heads: BTreeSet<_> = evs
            .iter()
            .map(|e| e.detail.lines().take(2).collect::<Vec<_>>().join(", "))
            .collect();
        let want = [
            "Browser: Chrome, Profile: Profile 1",
            "Browser: Opera GX, Profile: Default",
            "Browser: Opera GX, Profile: Opera GX Stable",
        ];
        assert_eq!(heads, want.map(str::to_owned).into());
        let keys: BTreeSet<_> = evs.iter().map(|e| &e.key).collect();
        assert_eq!(keys.len(), 3, "each profile has events of its own");
        // The browser is removed, and installed again with the same extensions.
        remove_dir_all(f.base.join("Chrome")).unwrap();
        assert!(f.scan().is_empty());
        for n in 3..60 {
            create_dir_all(
                f.base
                    .join(format!("Chrome/User Data/Profile {n}/Extensions")),
            )
            .unwrap();
        }
        assert_eq!(profiles(&f.browsers.roots).len(), MAX_PROFILES);
        assert_eq!(f.browsers.arm().len(), MAX_PROFILES);
    }

    #[test]
    fn names_from_the_language_files() {
        let mut f = Fake::new("ext-names");
        assert!(f.scan().is_empty());
        let manifest = |name: &str, locale: &str| {
            format!(r#"{{"name":"{name}","version":"1","default_locale":"{locale}"}}"#)
        };
        let locale = |dir: &Path, locale: &str, text: &str| {
            let dir = dir.join("_locales").join(locale);
            create_dir_all(&dir).unwrap();
            write(dir.join("messages.json"), text).unwrap();
        };
        let dir = f.add(1, "1", &manifest("__MSG_appName__", "pt_BR"));
        let text = r#"{"other":{"message":"no"},"APPNAME":{"description":"x","message":"Bloqueador \u0628\ud83d\ude00"}}"#;
        locale(&dir, "pt_BR", text);
        // Out of the folder, no such message, no file, and a name of only hidden characters.
        locale(&dir, "secret", r#"{"a":{"message":"secret"}}"#);
        let up = format!("../../../{}/1_0/_locales/secret", id(1));
        f.add(2, "1", &manifest("__MSG_a__", &up));
        let dir = f.add(3, "1", &manifest("__MSG_a__", "en"));
        locale(&dir, "en", r#"{"b":{"message":"no"}}"#);
        f.add(4, "1", &manifest("__MSG_a__", "en"));
        f.add(5, "1", &json(r"\u202e\u200b\n ", "1", ""));
        let mut names: Vec<_> = f.news().into_iter().map(|n| n.1).collect();
        names.sort();
        let mut want = vec!["Bloqueador \u{628}\u{1F600}".to_owned()];
        want.extend((2..6).map(id));
        want.sort();
        assert_eq!(names, want);
    }

    #[test]
    fn what_cannot_be_read_is_unknown() {
        let mut f = Fake::new("ext-broken");
        f.add(1, "1", &json("One", "1", ""));
        assert!(f.scan().is_empty());
        let huge = json("x", "1", &"\"tabs\",".repeat(200_000));
        assert!(huge.len() as u64 > MAX_MANIFEST);
        for (n, text) in ["", "{", "[]", r#"{"name":"x""#, &huge]
            .into_iter()
            .enumerate()
        {
            let known = f.add(1, &format!("2.{n}"), text);
            f.add(10 + n, "7.5", text);
            let news = f.news();
            // The new one, and the update of the known one.
            assert_eq!(news.len(), 2, "{n}");
            assert_eq!(news[0].1, id(10 + n));
            assert_eq!(news[1].0, Kind::ExtPermissions);
            assert!(news[1].2.ends_with("Permissions: could not be read"));
            assert!(news[0]
                .2
                .contains("Version: 7.5\nPermissions: could not be read"));
            // Readable now. Nothing says that what it may do is new.
            f.add(10 + n, "7.5", &json("x", "7.5", r#""tabs""#));
            assert!(f.scan().is_empty());
            // Of this one it is known what it could do before.
            write(
                known.join("manifest.json"),
                json("One", "2", &format!(r#""x{n}""#)),
            )
            .unwrap();
            let news = f.news();
            assert_eq!(news[0].0, Kind::ExtPermissions);
            assert!(news[0].2.ends_with(&format!("New: Use \"x{n}\"")));
        }
        // No folder is a file, and other folders are not extensions.
        let ext = f.profile().join("Extensions");
        write(ext.join(id(50)), "").unwrap();
        create_dir_all(ext.join(id(51))).unwrap();
        create_dir_all(ext.join(id(52)).join("1_0/manifest.json")).unwrap();
        create_dir_all(ext.join("Temp/1_0")).unwrap();
        create_dir_all(ext.join(id(1).to_uppercase() + "a")).unwrap();
        let news = f.news();
        assert_eq!((news.len(), news[0].1.clone()), (1, id(52)));
    }

    #[test]
    fn links_are_not_followed() {
        let mut f = Fake::new("ext-links");
        let outside = f.base.join("outside");
        create_dir_all(outside.join("1_0/_locales")).unwrap();
        write(outside.join("1_0/manifest.json"), json("Secret", "1", "")).unwrap();
        assert!(f.scan().is_empty());
        let link = |to: &Path, at: &Path| {
            let done = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([at, to])
                .output()
                .unwrap();
            assert!(done.status.success());
        };
        let ext = f.profile().join("Extensions");
        link(&outside, &ext.join(id(1)));
        create_dir_all(ext.join(id(2))).unwrap();
        link(&outside.join("1_0"), &ext.join(id(2)).join("1_0"));
        let named = r#"{"name":"__MSG_a__","version":"1","default_locale":"en"}"#;
        let dir = f.add(3, "1", named);
        create_dir_all(outside.join("en")).unwrap();
        write(
            outside.join("en/messages.json"),
            r#"{"a":{"message":"Secret"}}"#,
        )
        .unwrap();
        link(&outside, &dir.join("_locales"));
        let news = f.news();
        assert_eq!((news.len(), news[0].1.clone()), (1, id(3)));
        // A profile that is a link, and a folder of extensions that is one.
        link(&f.profile(), &f.base.join("Chrome/User Data/Profile 1"));
        assert_eq!(profiles(&f.browsers.roots).len(), 1);
        let second = f.base.join("Chrome/User Data/Profile 2");
        create_dir_all(&second).unwrap();
        write(second.join("Preferences"), "{}").unwrap();
        link(&ext, &second.join("Extensions"));
        assert!(f.scan().is_empty());
        assert!(f
            .ctx
            .get(&format!("ext:{}", second.display()), "")
            .is_none());
    }

    #[test]
    fn firefox_keeps_a_list() {
        let mut f = Fake::new("ext-firefox");
        let dir = f.base.join("Firefox/Profiles/ab12.default-release");
        create_dir_all(&dir).unwrap();
        assert!(f.scan().is_empty());
        let addon = |id: &str, more: &str| {
            format!(
                r#"{{"id":"{id}","version":"1.0","type":"extension","location":"app-profile",
                "defaultLocale":{{"name":"Name of {id}","creator":null}},{more}}}"#
            )
        };
        let list = |addons: &[String]| {
            let text = format!(r#"{{"schemaVersion":37,"addons":[{}]}}"#, addons.join(","));
            write(dir.join("extensions.json"), text).unwrap();
        };
        let own = addon("own@m", "\"a\":0").replace("app-profile", "app-builtin-addons");
        let theme = addon("theme@m", "\"a\":0").replace("\"extension\"", "\"theme\"");
        let none = addon("none@m", r#""userPermissions":null"#);
        let some =
            r#""userPermissions":{"permissions":["tabs","sessions"],"origins":["<all_urls>"]}"#;
        list(&[own, theme, none, addon("{some}", some)]);
        let mut news = f.news();
        news.sort_by(|a, b| a.1.cmp(&b.1));
        let names: Vec<_> = news.iter().map(|n| n.1.as_str()).collect();
        assert_eq!(names, ["Name of none@m", "Name of {some}"]);
        let head = "Browser: Firefox\nProfile: ab12.default-release\nVersion: 1.0\n";
        assert_eq!(news[1].2, format!("{head}May: {ALL}"));
        // Cut off, not a list, too large: nothing is known, so nothing has changed.
        let good = std::fs::read(dir.join("extensions.json")).unwrap();
        let mut large = good.clone();
        large.resize(MAX_LIST as usize + 1, b' ');
        for bad in [&good[..good.len() - 1], b"{}", b"", &large] {
            write(dir.join("extensions.json"), bad).unwrap();
            assert!(f.scan().is_empty());
            f.ctx.now += Duration::from_secs(10);
            assert!(f.scan().is_empty());
        }
        write(dir.join("extensions.json"), good).unwrap();
        assert!(f.scan().is_empty());
        let more = r#""userPermissions":{"permissions":["browsingData"],"origins":[]}"#;
        list(&[
            addon("none@m", more).replace("1.0", "1.1"),
            addon("{some}", some),
        ]);
        let news = f.news();
        assert_eq!((news.len(), news[0].0), (1, Kind::ExtPermissions));
        assert!(news[0]
            .2
            .ends_with("New: Clear your history, cookies and other browsing data"));
    }

    /// On the real thread and in a real file: what was installed while the program was off.
    #[test]
    fn nothing_is_lost_between_two_runs() {
        use crate::events::store::{page, Filter};
        use crate::events::watch::{start_with, tests::until};
        use crate::events::{on_db, test_writer};
        let f = Fake::new("ext-runs");
        f.add(1, "1", &json("One", "1", ""));
        let (shared, dir, writer) = test_writer("ext-runs-db");
        let run = || {
            let base = f.base.join("Chrome/User Data");
            start_with(&shared, move |_| {
                let root = Root {
                    browser: "Chrome",
                    dir: base,
                    layout: Layout::Chromium,
                };
                let (roots, (watches, reads)) = (vec![root], Default::default());
                vec![Box::new(Browsers {
                    roots,
                    watches,
                    reads,
                })]
            })
        };
        let count = |sql: &'static str| {
            on_db(&shared, move |c| {
                c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
            })
            .unwrap()
        };
        let seen = || count("SELECT count(*) FROM baseline WHERE key<>'' AND src<>'ext-profiles'");
        let watcher = run();
        until(|| seen() == 1);
        watcher.stop();
        f.add(2, "1", &json("Two", "1", ""));
        for _ in 0..2 {
            let watcher = run();
            until(|| seen() == 2);
            watcher.stop();
        }
        let evs = on_db(&shared, |c| page(c, &Filter::default(), None, 9).unwrap()).unwrap();
        let evs: Vec<_> = evs
            .iter()
            .map(|s| (s.ev.subject.as_str(), s.ev.n))
            .collect();
        assert_eq!(evs, [("Two", 1)]);
        let stop = crate::recorder::WriterMsg::Stop;
        shared.writer.get().unwrap().send(stop).unwrap();
        writer.join().unwrap();
        let _ = remove_dir_all(dir);
    }

    #[test]
    fn asks_as_the_browsers_do() {
        let new = |was: &[&str], is: &[&str]| {
            let set = |list: &[&str]| {
                let list: Vec<_> = list.iter().map(|p| p.to_string()).collect();
                let all = permissions(&list).unwrap();
                asks(all.iter().map(String::as_str))
            };
            new_asks("New", &set(is), &set(was))
                .join("|")
                .replace("New: ", "")
        };
        let same = |was: &[&str], is: &[&str]| assert_eq!(new(was, is), "", "{was:?} {is:?}");
        same(&[], &QUIET);
        same(&[], &["chrome://favicon/*", "file:///*", "", "\u{202E}"]);
        // All websites include what can be seen on them.
        for all in [
            "<all_urls>",
            "*://*/*",
            "http://*/*",
            "https://*.com/*",
            "proxy",
        ] {
            let less = [
                "tabs",
                "topSites",
                "favicon",
                "webNavigation",
                "declarativeNetRequest",
            ];
            same(&[all], &less);
            same(&[all], &["https://a.org/*", "*://*.b.org/*"]);
            same(&[all], &["<all_urls>"]);
            assert_eq!(new(&["tabs", "https://a.org/*"], &[all]), ALL);
        }
        same(&["history"], &["tabs", "topSites"]);
        same(&["tabs"], &["webNavigation", "favicon"]);
        assert_eq!(new(&["topSites"], &["tabs"]), HISTORY);
        assert_eq!(new(&["tabs"], &["declarativeNetRequest"]), BLOCK);
        let site = "Read and change your data on ";
        same(
            &["*://*.a.org/*"],
            &[
                "https://a.org/x/*",
                "https://mail.A.org/*",
                "*://*.b.a.org/",
            ],
        );
        assert_eq!(
            new(&["*://*.a.org/*"], &["*://ba.org/*"]),
            format!("{site}ba.org")
        );
        assert_eq!(
            new(&["*://a.org/*"], &["*://*.a.org/*"]),
            format!("{site}all of a.org")
        );
        assert_eq!(
            new(&[], &["https://a.org/1", "http://a.org/2"]),
            format!("{site}a.org")
        );
        assert_eq!(new(&[], &["later"]), "Use \"later\"");
        let many: Vec<_> = (0..900).map(|n| format!("https://s{n}.org/*")).collect();
        let many: Vec<_> = many.iter().map(String::as_str).collect();
        let lines = new(&[], &many);
        assert_eq!(lines.split('|').count(), 11);
        assert!(lines.ends_with("The same on 890 more websites"));
        let many: Vec<_> = (0..1001).map(|n| format!("p{n}")).collect();
        assert_eq!(permissions(&many), None);
        assert_eq!(permissions(&["x".repeat(127) + "é"; 1]).unwrap().len(), 1);
        for (i, (name, _)) in ASKS.iter().enumerate() {
            assert!(
                !QUIET.contains(name) && !ASKS[..i].iter().any(|a| a.0 == *name),
                "{name}"
            );
        }
    }

    #[test]
    fn everything_a_manifest_can_ask_for() {
        let text = "\u{FEFF}// a comment, as browsers allow\n{ /* one more */ \"name\": \"N\\u00e4\\\"\\\\\",
            \"version\": \"1.0\", \"other\": [1, -2.5e+3, true, null, {\"permissions\": [\"no\"]}, \"}\"],
            \"permissions\": [\"tabs\", {\"fileSystem\": [\"write\"]}, 5, \"tabs\"],
            \"host_permissions\": [\"https://a.org/*\"], \"optional_permissions\": [\"history\"],
            \"content_scripts\": [{\"js\": [\"x.js\"], \"matches\": [\"*://b.org/*\"]}, null],
            \"devtools_page\": \"d.html\",
            \"chrome_url_overrides\": {\"newtab\": \"n.html\", \"history\": \"h.html\"},
            \"chrome_settings_overrides\": {\"search_provider\": {\"name\": \"S\"}} } // end";
        let m = manifest(text.as_bytes()).unwrap();
        assert_eq!((m.name.as_str(), m.version.as_str()), ("Nä\"\\", "1.0"));
        let want = [
            "//a.org",
            "//b.org",
            "fileSystem",
            "override.devtools",
            "override.newtab",
            "override.search_provider",
            "tabs",
        ];
        assert_eq!(m.perms.unwrap(), want.map(str::to_owned).into());
        let kind = br#"{"name":5,"version":[1],"permissions":"tabs","content_scripts":{}}"#;
        let m = manifest(kind).unwrap();
        assert_eq!((m.name.as_str(), m.perms.unwrap().len()), ("", 0));
    }

    /// Cut off anywhere, with any byte changed, or nested without an end: no panic, no overflow
    /// and no circles.
    #[test]
    fn hostile_json() {
        let good = r#"{"name":"a\u00e9\n","x":{"y":[1,"\"",{}]},/*c*/"permissions":["t",{"k":1}]}"#;
        assert!(manifest(good.as_bytes()).is_some());
        for i in 0..good.len() {
            assert!(manifest(&good.as_bytes()[..i]).is_none(), "{i}");
            for b in [
                0, b'"', b'\\', b'{', b'}', b'[', b']', b',', b':', b'/', b'u', 0xFF,
            ] {
                let mut bad = good.as_bytes().to_vec();
                bad[i] = b;
                let _ = (manifest(&bad), message(&bad, "x"), firefox(&bad));
            }
        }
        let begun = Instant::now();
        for (open, close) in [
            ("[", "]"),
            ("{\"permissions\":", "}"),
            ("//", "\n"),
            ("/*", "*/"),
        ] {
            for inner in ["\"x\":", "\"permissions\":", "\"content_scripts\":", ""] {
                let n = 1_000_000 / open.len();
                let text = format!("{{{inner}{}{}", open.repeat(n), close.repeat(n));
                let _ = (manifest(text.as_bytes()), firefox(text.as_bytes()));
            }
        }
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "{:?}",
            begun.elapsed()
        );
    }

    /// Holds an oplock on `path` in another thread, for 5 seconds or until the sender goes.
    fn oplock(path: PathBuf, folder: bool) -> impl Drop {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::mpsc::{channel, Sender};
        use windows::Win32::System::Ioctl::*;
        use windows::Win32::System::IO::{DeviceIoControl, OVERLAPPED};

        struct Held(Option<Sender<()>>, Option<std::thread::JoinHandle<()>>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.take();
                self.1.take().unwrap().join().unwrap();
            }
        }
        let (stop, stopped) = channel::<()>();
        let (ready, is_ready) = channel();
        let thread = std::thread::spawn(move || {
            let mut ov = Box::new(OVERLAPPED::default());
            let mut out = REQUEST_OPLOCK_OUTPUT_BUFFER::default();
            let input = REQUEST_OPLOCK_INPUT_BUFFER {
                StructureVersion: 1,
                StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
                RequestedOplockLevel: 3,
                Flags: 1,
            };
            // Overlapped, and a folder shares nothing: listing it would break that.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(if folder { 0 } else { 7 })
                .custom_flags(0x4200_0000)
                .open(path)
                .unwrap();
            let handle = HANDLE(file.as_raw_handle());
            // SAFETY: the buffers outlive the handle, which ends the request.
            let pending = unsafe {
                if folder {
                    DeviceIoControl(
                        handle,
                        FSCTL_REQUEST_OPLOCK,
                        Some(&input as *const _ as _),
                        size_of_val(&input) as u32,
                        Some(&mut out as *mut _ as _),
                        size_of_val(&out) as u32,
                        None,
                        Some(&mut *ov),
                    )
                } else {
                    let code = FSCTL_REQUEST_OPLOCK_LEVEL_1;
                    DeviceIoControl(handle, code, None, 0, None, 0, None, Some(&mut *ov))
                }
            };
            assert_eq!(pending.unwrap_err().code().0 as u32, 0x8007_03E5);
            ready.send(()).unwrap();
            let _ = stopped.recv_timeout(Duration::from_secs(5));
            drop(file);
        });
        is_ready.recv().unwrap();
        Held(Some(stop), Some(thread))
    }

    #[test]
    fn an_oplock_holds_up_no_scan() {
        let mut f = Fake::new("ext-oplock");
        assert!(f.scan().is_empty());
        let dir = f.add(1, "1", &json("One", "1", ""));
        let other = f.profile().join("Extensions").join(id(2));
        create_dir_all(other.join("1_0")).unwrap();
        let _file = oplock(dir.join("manifest.json"), false);
        let _folder = oplock(other, true);
        let begun = Instant::now();
        f.browsers.arm();
        let news = f.news();
        assert!(begun.elapsed() < Duration::from_secs(4), "it waited");
        assert_eq!(news.len(), 1);
        assert!(news[0].2.ends_with("Permissions: could not be read"));
    }

    #[test]
    fn long_names_are_cut() {
        let name = "n".repeat(100_000);
        let mut f = Fake::new("ext-long");
        f.add(1, "1", &json(&name, "1", ""));
        let all = &profiles(&f.browsers.roots)[0];
        let found = all.extensions(&f.ctx, &mut f.browsers.reads).unwrap();
        assert_eq!(found[0].name.len(), MAX_NAME);
        let list = format!(
            r#"{{"addons":[{{"id":"a@m","type":"extension","defaultLocale":{{"name":"{name}"}}}}]}}"#
        );
        assert_eq!(firefox(list.as_bytes()).unwrap()[0].name.len(), MAX_NAME);
    }

    #[test]
    fn reading_and_keeping_are_limited() {
        let mut f = Fake::new("ext-budget");
        assert!(f.scan().is_empty());
        let dir = f.add(1, "1", &json("One", "1", ""));
        let profile = &profiles(&f.browsers.roots)[0];
        let mut reads = Reads {
            bytes: MAX_SCAN,
            ..Reads::default()
        };
        let found = profile.extensions(&f.ctx, &mut reads).unwrap();
        assert_eq!(parts(&found[0].value).2, None);
        // A broken one is read once, until it changes.
        write(dir.join("manifest.json"), "{").unwrap();
        for want in [1, 0] {
            reads.bytes = 0;
            profile.extensions(&f.ctx, &mut reads).unwrap();
            assert_eq!(reads.bytes, want);
        }
        // About 30 KB of permissions each: not all 40 are kept.
        let many: Vec<_> = (0..1000)
            .map(|n| format!(r#""permission-{n:020}""#))
            .collect();
        for n in 0..40 {
            f.add(n, "2", &json("x", "2", &many.join(",")));
        }
        f.scan();
        let src = profile.src();
        let value = |n| f.ctx.get(&src, &id(n)).unwrap();
        let unknown = (0..40).filter(|n| parts(value(*n)).2.is_none()).count();
        assert!((1..40).contains(&unknown), "{unknown}");
    }

    #[test]
    fn an_unreadable_update_keeps_what_it_could() {
        let mut f = Fake::new("ext-update");
        f.add(1, "1", &json("One", "1", r#""tabs""#));
        assert!(f.scan().is_empty());
        let dir = f.add(1, "2", "{");
        let news = f.news();
        assert_eq!((news.len(), news[0].0), (1, Kind::ExtPermissions));
        assert!(news[0]
            .2
            .ends_with("Version: 2\nPermissions: could not be read"));
        assert!(f.scan().is_empty());
        let perms = r#""tabs","bookmarks""#;
        write(dir.join("manifest.json"), json("One", "2", perms)).unwrap();
        let news = f.news();
        assert_eq!(news.len(), 1);
        assert!(news[0]
            .2
            .ends_with("2\nNew: Read and change your bookmarks"));
    }

    #[test]
    fn a_profile_that_is_gone_is_forgotten() {
        let mut f = Fake::new("ext-gone");
        f.add(1, "1", &json("One", "1", ""));
        assert!(f.scan().is_empty());
        let src = profiles(&f.browsers.roots)[0].src();
        let away = f.base.join("away");
        // Out of reach for a moment.
        rename(f.profile(), &away).unwrap();
        assert!(f.scan().is_empty());
        rename(&away, f.profile()).unwrap();
        f.ctx.now += Duration::from_secs(10);
        assert!(f.scan().is_empty());
        assert!(f.ctx.get(&src, &id(1)).is_some());
        // Gone.
        rename(f.profile(), &away).unwrap();
        assert!(f.scan().is_empty());
        f.ctx.now += Duration::from_secs(10);
        assert!(f.scan().is_empty());
        assert!(f.ctx.get(&src, "").is_none() && f.ctx.get(&src, &id(1)).is_none());
        rename(&away, f.profile()).unwrap();
        assert!(f.scan().is_empty());
    }

    #[test]
    fn nothing_is_read_through_a_link() {
        let f = Fake::new("ext-final");
        f.add(1, "1", &json("One", "1", ""));
        let link = |to: &Path, at: &Path| {
            let done = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([at, to])
                .output()
                .unwrap();
            assert!(done.status.success());
        };
        // The file is not where it was looked for.
        let mut profile = profiles(&f.browsers.roots).remove(0);
        let real = profile.real.clone();
        let path = format!(r"Extensions\{}\1_0\manifest.json", id(1));
        let mut reads = Reads::default();
        assert!(profile
            .read(&mut reads, &path, MAX_MANIFEST, manifest)
            .is_ok());
        profile.real = real.with_file_name("Elsewhere");
        assert!(profile
            .read(&mut reads, &path, MAX_MANIFEST, manifest)
            .is_err());
        // `Preferences` that is a link.
        let other = f.base.join("Chrome/User Data/Profile 1");
        create_dir_all(&other).unwrap();
        link(&f.base, &other.join("Preferences"));
        assert_eq!(profiles(&f.browsers.roots).len(), 1);
        // The folder of a browser that is a link.
        rename(f.base.join("Chrome/User Data"), f.base.join("moved")).unwrap();
        link(&f.base.join("moved"), &f.base.join("Chrome/User Data"));
        assert!(profiles(&f.browsers.roots).is_empty());
    }

    fn soon(handles: &[HANDLE]) -> bool {
        let one = |h: &HANDLE| unsafe { WaitForSingleObject(*h, 0) } == WAIT_OBJECT_0;
        (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            handles.iter().any(one)
        })
    }

    /// [Q14] The watch signals, and does not hold up a browser that updates, or its removal.
    #[test]
    fn a_watched_folder_can_be_changed_and_deleted() {
        let mut f = Fake::new("ext-watch");
        let dir = f.add(1, "1", "{}");
        let handles = f.browsers.arm();
        assert_eq!(handles.len(), 1);
        // An update: a new version comes from another folder, the old one goes.
        let temp = f.profile().join("Temp");
        create_dir_all(&temp).unwrap();
        rename(&temp, dir.with_file_name("2_0")).unwrap();
        assert!(soon(&handles));
        remove_dir_all(&dir).unwrap();
        // The signal is taken, and what comes next signals again.
        let handles = f.browsers.arm();
        if soon(&handles) {
            f.browsers.arm();
        }
        rename(
            dir.parent().unwrap(),
            dir.parent().unwrap().with_file_name("x"),
        )
        .unwrap();
        assert!(soon(&handles));
        let handles = f.browsers.arm();
        // Removed: a signal, then nothing to watch, and nothing that signals in circles.
        remove_dir_all(f.base.join("Chrome")).unwrap();
        assert!(!f.base.join("Chrome").exists());
        assert!(soon(&handles));
        assert!(f.browsers.arm().is_empty());
        // Installed again: a profile without extensions, then with its first.
        create_dir_all(f.profile()).unwrap();
        write(f.profile().join("Preferences"), "{}").unwrap();
        let handles = f.browsers.arm();
        f.add(1, "1", "{}");
        assert!(soon(&handles));
        f.browsers.arm();
        f.add(2, "1", "{}");
        assert!(soon(&f.browsers.arm()) || f.browsers.watches.len() == 1);
    }

    #[test]
    fn arming_and_scanning_leave_no_handles() {
        in_child("events::browsers::tests::handles_after_100_rounds");
    }

    #[test]
    #[ignore] // run by the test above, alone in its process
    fn handles_after_100_rounds() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut f = Fake::new("ext-handles");
        let mut before = 0;
        for i in 0..110 {
            f.add(i % 5, &i.to_string(), &json("x", "1", ""));
            f.browsers.arm();
            f.scan();
            if i % 7 == 0 {
                remove_dir_all(f.profile().join("Extensions")).unwrap();
            }
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            if i == 9 {
                before = n;
            }
            assert!(i < 9 || n <= before + 1, "{before} {n}");
        }
    }

    /// The browsers of this PC, read only. Prints counts and no names:
    /// `cargo test --release --lib pc_extensions -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn pc_extensions() {
        let mut b = Browsers {
            roots: roots(),
            watches: HashMap::new(),
            reads: Reads::default(),
        };
        let mut ctx = Ctx::default();
        let begun = Instant::now();
        let handles = b.arm().len();
        assert!(b.scan(&mut ctx).unwrap().is_empty());
        println!("{handles} watches, first scan {:?}", begun.elapsed());
        let begun = Instant::now();
        assert!(b.scan(&mut ctx).unwrap().is_empty());
        println!("second scan {:?}", begun.elapsed());
        for p in profiles(&b.roots) {
            let all = p.extensions(&Ctx::default(), &mut Reads::default());
            let all = all.unwrap();
            let named = all.iter().filter(|f| !f.name.is_empty()).count();
            let raw = all.iter().filter(|f| f.name.starts_with("__MSG_")).count();
            let read = all.iter().filter(|f| parts(&f.value).2.is_some()).count();
            let other = all.iter().filter_map(|f| parts(&f.value).2).flat_map(asks);
            let other = other.filter(|a| a.starts_with("Use ")).count();
            println!(
                "{}: {} extensions, {named} with a name ({raw} raw), {read} read, {other} \
                 permissions in neither list",
                p.browser,
                all.len()
            );
            assert_eq!((named, raw, read), (all.len(), 0, all.len()));
            assert_eq!(ctx.diff(&p.src(), Vec::new()), Diff::default());
        }
    }
}
