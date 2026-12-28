//! Programs that start with Windows. S4.
//!
//! Not covered: RunOnce, policies, services, Winlogon, tasks of Windows itself and other hidden
//! places.
//!
//! Every text here comes from other programs, some of which run with fewer rights than we do. It is
//! cleaned before it is shown, and no entry can hide the others: one that cannot be read is listed
//! as such. If a whole place cannot be read, there is no list at all.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Error, Interface, Owned, Result, BSTR, HSTRING};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_DATA, ERROR_NOT_FOUND, ERROR_UNSUPPORTED_TYPE, E_FAIL,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Power::GetDevicePowerState;
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_QWORD};
use windows::Win32::System::TaskScheduler::{
    IComHandlerAction, IExecAction, IRegisteredTask, ITaskFolder, TASK_ENUM_HIDDEN,
    TASK_TRIGGER_LOGON,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, IShellLinkW, SHGetKnownFolderPath,
    SHLoadIndirectString, ShellLink, KF_FLAG_DEFAULT, SLGP_RAWPATH,
};

use crate::apps::{clean, resolve_info, MAX_NAME};
use crate::lang;
use crate::open;
use crate::reg::{self, Root};
use crate::setup::{name, task::service, EXE};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
/// Whether an entry is on: one value per entry, with the same name.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
const STORE: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";
const PACKAGES: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

/// The longest command line of Windows, in characters.
const MAX_COMMAND: usize = 32_767;
/// Programs that only run something else. Their name and publisher would say nothing about it, or
/// make it look as if it came from Microsoft.
const HOSTS: [&str; 12] = [
    "cmd",
    "conhost",
    "cscript",
    "explorer",
    "msbuild",
    "mshta",
    "powershell",
    "pwsh",
    "regsvr32",
    "rundll32",
    "wscript",
    "wt",
];

pub(crate) const BAD_RECORD: &str = n!("Windows' on/off record of this entry cannot be read");
pub(crate) const BAD_ENTRY: &str = n!("This entry cannot be read");
const POLICY: &str = n!("Set by your organization");

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    RunUser,
    RunMachine,
    RunMachine32,
    FolderUser,
    FolderCommon,
    Task,
    Store,
}

const SOURCES: [Source; 7] = [
    Source::RunUser,
    Source::RunMachine,
    Source::RunMachine32,
    Source::FolderUser,
    Source::FolderCommon,
    Source::Task,
    Source::Store,
];

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub source: Source,
    /// Unique within its source, and the same at every call. As the other program wrote it: for
    /// `set` and for comparing, never to show.
    pub id: String,
    pub name: String,
    /// Up to 32,767 characters.
    pub command: String,
    /// `None`: not found, or on a drive that is asleep or on the network and so was not asked.
    pub file: Option<PathBuf>,
    /// What the file claims. Proves nothing. Empty: not known.
    pub publisher: String,
    pub enabled: bool,
    /// Why it cannot be switched, in the language of the user.
    pub locked: Option<&'static str>,
}

/// An entry as Windows has it.
struct Raw {
    id: String,
    /// The name if its file has none.
    name: String,
    command: String,
    enabled: bool,
    locked: Option<&'static str>,
}

/// Everything that starts when the user signs in, on or off. An error if any of the places could
/// not be read. Starts no program and wakes no drive.
pub fn list() -> Result<Vec<Item>> {
    let _com = Com::start();
    let mut items = Vec::new();
    for source in SOURCES {
        items.extend(read(&source)?.into_iter().map(|raw| item(&source, raw)));
    }
    Ok(items)
}

/// Switches an entry of `list` on or off, as Task Manager does. It says no more than that Windows
/// has kept it: a program that runs already goes on.
pub fn set(source: &Source, id: &str, on: bool) -> Result<()> {
    let _com = Com::start();
    let find = || -> Result<Raw> {
        let found = read(source)?.into_iter().find(|r| r.id == id);
        found.ok_or_else(|| Error::new(ERROR_NOT_FOUND.to_hresult(), t!("This entry is gone")))
    };
    let raw = find()?;
    if let Some(why) = raw.locked {
        return Err(Error::new(ERROR_ACCESS_DENIED.to_hresult(), lang::get(why)));
    }
    if raw.enabled == on {
        return Ok(());
    }
    match approved(source) {
        Some((root, key)) => {
            reg::create(root, &key, false)?;
            let old = reg::bytes(root, &key, id)?;
            reg::set_bytes(root, &key, id, &record(old.as_deref(), on, unix_now()))?;
        }
        None if *source == Source::Task => {
            // SAFETY: COM calls.
            unsafe { root_folder()?.GetTask(&id.into())?.SetEnabled(on.into())? }
        }
        None => {
            let key = format!(r"{STORE}\{id}");
            reg::set_number(Root::User, &key, "State", if on { 2 } else { 1 })?; // lang: no
            if !on {
                set_disabled_time(&key, unix_now())?;
            }
        }
    }
    if find()?.enabled != on {
        return Err(Error::new(E_FAIL, t!("Windows did not keep the change")));
    }
    Ok(())
}

fn read(source: &Source) -> Result<Vec<Raw>> {
    match source {
        Source::RunUser => run_key(source, Root::User, RUN),
        Source::RunMachine => run_key(source, Root::Machine, RUN),
        Source::RunMachine32 => run_key(source, Root::Machine, RUN32),
        Source::FolderUser | Source::FolderCommon => folder(source),
        Source::Task => tasks(),
        Source::Store => store(),
    }
}

fn item(source: &Source, raw: Raw) -> Item {
    let file = file_of(&raw.command);
    let mut name = clean(&raw.name, MAX_NAME);
    let mut publisher = String::new();
    if let Some(path) = file.as_ref().filter(|f| !is_host(f)) {
        let (from_file, by, ..) = resolve_info(&path.to_string_lossy());
        publisher = by;
        // A task has a name of its own, and it is the one the user finds in Task Scheduler.
        if *source != Source::Task {
            name = from_file;
        }
    }
    if name.is_empty() {
        name = t!("Unnamed").into();
    }
    Item {
        source: source.clone(),
        id: raw.id,
        name,
        command: clean(&raw.command, MAX_COMMAND),
        file,
        publisher,
        enabled: raw.enabled,
        locked: raw.locked.map(lang::get),
    }
}

fn is_host(file: &Path) -> bool {
    let stem = file.file_stem().unwrap_or_default();
    HOSTS.iter().any(|h| stem.eq_ignore_ascii_case(h))
}

// ---- Run keys and startup folders ----

/// Where Windows keeps the on/off records of a source, if it is one with such records.
fn approved(source: &Source) -> Option<(Root, String)> {
    // lang: no
    let (root, key) = match source {
        Source::RunUser => (Root::User, "Run"),
        Source::RunMachine => (Root::Machine, "Run"),
        Source::RunMachine32 => (Root::Machine, "Run32"),
        Source::FolderUser => (Root::User, "StartupFolder"),
        Source::FolderCommon => (Root::Machine, "StartupFolder"),
        Source::Task | Source::Store => return None,
    };
    Some((root, format!(r"{APPROVED}\{key}")))
}

fn run_key(source: &Source, root: Root, key: &str) -> Result<Vec<Raw>> {
    let mut found = Vec::new();
    for id in reg::values(root, key)? {
        let command = match readable(reg::text(root, key, &id))? {
            Some(Some(command)) if command.trim().is_empty() => continue, // starts nothing
            Some(Some(command)) => Some(command),
            // Removed since we have its name. Or that name hides from the usual functions, with a
            // NUL in it for example.
            Some(None) if !reg::values(root, key)?.contains(&id) => continue,
            Some(None) | None => None,
        };
        found.push(with_record(source, id.clone(), id, command)?);
    }
    Ok(found)
}

fn folder(source: &Source) -> Result<Vec<Raw>> {
    let id = match source {
        Source::FolderUser => FOLDERID_Startup,
        _ => FOLDERID_CommonStartup,
    };
    // SAFETY: Windows allocates the text; it is freed once.
    let dir = unsafe {
        let text = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None)?;
        let dir = OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0 as _));
        dir
    };
    let mut found = Vec::new();
    let files = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(found),
        files => files?,
    };
    for file in files {
        let file = file?;
        let name = file.file_name();
        if name.eq_ignore_ascii_case("desktop.ini") || file.file_type()?.is_dir() {
            continue;
        }
        let path = file.path();
        let is_link = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        // A link without a file, such as one to a Store app, is shown as itself.
        let command = is_link.then(|| link(&path).ok()).flatten();
        let command = command.unwrap_or_else(|| format!("\"{}\"", path.display()));
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = name.to_string_lossy().into_owned();
        found.push(with_record(source, name, stem.into(), Some(command))?);
    }
    Ok(found)
}

/// `command`: `None` if it cannot be read.
fn with_record(source: &Source, id: String, name: String, command: Option<String>) -> Result<Raw> {
    let (root, key) = approved(source).ok_or(E_FAIL)?;
    let record = readable(reg::bytes(root, &key, &id))?;
    let locked = match (&command, &record) {
        (None, _) => Some(BAD_ENTRY),
        (_, None) => Some(BAD_RECORD),
        _ => None,
    };
    Ok(Raw {
        id,
        name,
        command: command.unwrap_or_default(),
        enabled: is_on(record.flatten().as_deref()),
        locked,
    })
}

/// No record means on.
fn is_on(record: Option<&[u8]>) -> bool {
    !record.and_then(|r| r.first()).is_some_and(|b| b % 2 == 1)
}

/// The record to write: 02 is on, 03 is off since the time behind it. Some have a 4 on top, which
/// stays.
fn record(old: Option<&[u8]>, on: bool, now: u64) -> [u8; 12] {
    let mut new = [0; 12];
    new[0] = 2 | (old.and_then(|r| r.first()).unwrap_or(&0) & 4) | u8::from(!on);
    if !on {
        // FILETIME: units of 100 ns since 1601.
        let time = (now + 11_644_473_600) * 10_000_000;
        new[4..].copy_from_slice(&time.to_le_bytes());
    }
    new
}

fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

/// `None`: something is there, but of a kind that does not belong there. Any program of the user
/// can write that, so it is no reason to give up on the rest.
fn readable<T>(read: Result<T>) -> Result<Option<T>> {
    let odd = [ERROR_UNSUPPORTED_TYPE, ERROR_INVALID_DATA].map(|e| e.to_hresult());
    match read {
        Ok(v) => Ok(Some(v)),
        Err(e) if odd.contains(&e.code()) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The command line a link stands for. The target is not looked for or touched.
pub(crate) fn link(path: &Path) -> Result<String> {
    let (mut to, mut args) = (vec![0; 1024], vec![0; MAX_COMMAND]);
    // SAFETY: COM calls; both buffers are longer than what Windows writes into them.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        file.Load(&HSTRING::from(path), STGM_READ)?;
        link.GetPath(&mut to, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        link.GetArguments(&mut args)?;
    }
    let to = text(&to);
    if to.is_empty() {
        return Err(ERROR_NOT_FOUND.into());
    }
    Ok(command(&to, &text(&args)))
}

/// Up to the first NUL.
fn text(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn command(file: &str, args: &str) -> String {
    let file = file.trim().trim_matches('"');
    if args.trim().is_empty() {
        format!("\"{file}\"")
    } else {
        format!("\"{file}\" {}", args.trim())
    }
}

// ---- Tasks ----

/// Tasks that start when someone signs in. Without administrator rights, Windows leaves out some.
fn tasks() -> Result<Vec<Raw>> {
    let mut found = Vec::new();
    let mut folders = vec![root_folder()?];
    // SAFETY: COM calls; the collections count from 1.
    unsafe {
        while let Some(folder) = folders.pop() {
            let tasks = folder.GetTasks(TASK_ENUM_HIDDEN.0)?;
            for i in 1..=tasks.Count()? {
                found.extend(task(&tasks.get_Item(&VARIANT::from(i))?)?);
            }
            let inner = folder.GetFolders(0)?;
            for i in 1..=inner.Count()? {
                let folder = inner.get_Item(&VARIANT::from(i))?;
                // Windows' own.
                if !text(&folder.Path()?).eq_ignore_ascii_case(r"\Microsoft") {
                    folders.push(folder);
                }
            }
        }
    }
    Ok(found)
}

fn root_folder() -> Result<ITaskFolder> {
    // SAFETY: a COM call.
    unsafe { service()?.GetFolder(&BSTR::from(r"\")) }
}

/// `None`: does not start at logon, or is our own.
fn task(task: &IRegisteredTask) -> Result<Option<Raw>> {
    // SAFETY: COM calls that write to our variables.
    unsafe {
        let id = text(&task.Path()?);
        let definition = match task.Definition() {
            Ok(d) => d,
            // SCHED_E_*: Windows cannot make sense of this task and does not run it either.
            Err(e) if e.code().0 as u32 & 0xffff_ff00 == 0x8004_1300 => return Ok(None),
            Err(e) => return Err(e),
        };
        let (triggers, mut n, mut at_logon) = (definition.Triggers()?, 0, false);
        triggers.Count(&mut n)?;
        for i in 1..=n {
            let trigger = triggers.get_Item(i)?;
            let (mut kind, mut on) = Default::default();
            trigger.Type(&mut kind)?;
            trigger.Enabled(&mut on)?;
            at_logon |= kind == TASK_TRIGGER_LOGON && on.as_bool();
        }
        if !at_logon {
            return Ok(None);
        }
        let (actions, mut commands) = (definition.Actions()?, Vec::new());
        actions.Count(&mut n)?;
        for i in 1..=n {
            let action = actions.get_Item(i)?;
            let (mut a, mut b) = Default::default();
            commands.push(if let Ok(exec) = action.cast::<IExecAction>() {
                exec.Path(&mut a)?;
                exec.Arguments(&mut b)?;
                command(&text(&a), &text(&b))
            } else if let Ok(com) = action.cast::<IComHandlerAction>() {
                com.ClassId(&mut a)?;
                com.Data(&mut b)?;
                format!("COM class {} {}", text(&a), text(&b)) // lang: no
            } else {
                t!("Shows a message or sends one").into()
            });
        }
        let command = commands.join("; ");
        // Its switch is "Start with Windows" in Settings.
        if is_own(&id, &command) {
            return Ok(None);
        }
        Ok(Some(Raw {
            name: text(&task.Name()?),
            id,
            command,
            enabled: task.Enabled()?.as_bool(),
            locked: None,
        }))
    }
}

/// The task that starts this program. Another one of that name is listed.
fn is_own(id: &str, command: &str) -> bool {
    id == name!(r"\Task Control", "") && command == format!("\"{EXE}\"")
}

// ---- Store apps ----

fn store() -> Result<Vec<Raw>> {
    let user = Root::User;
    let packages = reg::subkeys(user, PACKAGES)?;
    let mut found = Vec::new();
    for family in reg::subkeys(user, STORE)? {
        // Records of removed apps stay behind.
        let Some(package) = packages.iter().rfind(|p| in_family(p, &family)) else {
            continue;
        };
        for task in reg::subkeys(user, &format!(r"{STORE}\{family}"))? {
            let id = format!(r"{family}\{task}");
            let state = readable(reg::number(user, &format!(r"{STORE}\{id}"), "State"))?; // lang: no
            if state == Some(None) {
                continue; // something else that Windows notes about the app
            }
            let (enabled, locked) = store_state(state.flatten());
            found.push(Raw {
                command: id.clone(),
                id,
                name: package_name(package)?.unwrap_or_else(|| family.clone()),
                enabled,
                locked,
            });
        }
    }
    Ok(found)
}

/// The numbers of `StartupTaskState`.
fn store_state(state: Option<u32>) -> (bool, Option<&'static str>) {
    match state {
        Some(0 | 1) => (false, None),
        Some(2) => (true, None),
        Some(3) => (false, Some(POLICY)),
        Some(4) => (true, Some(POLICY)),
        _ => (false, Some(BAD_RECORD)),
    }
}

/// `package` is `name_version_processor_resource_publisher`, `family` is `name_publisher`. Packages
/// that only add languages or picture sizes have `split.` in the resource.
fn in_family(package: &str, family: &str) -> bool {
    let ends = |s: &str| {
        Some((
            s.split_once('_')?.0.to_owned(),
            s.rsplit_once('_')?.1.to_owned(),
        ))
    };
    ends(package).is_some_and(|p| Some(p) == ends(family)) && !package.contains("_split.")
}

/// The name in the user's language.
fn package_name(package: &str) -> Result<Option<String>> {
    let key = format!(r"{PACKAGES}\{package}");
    let name = readable(reg::text(Root::User, &key, "DisplayName"))?.flatten();
    let Some(name) = name.and_then(|n| name_source(package, n)) else {
        return Ok(None);
    };
    if !name.starts_with("@{") {
        return Ok(Some(name));
    }
    let mut buf = [0; 1024];
    // SAFETY: Windows writes at most the length of `buf`, with a NUL.
    let loaded = unsafe { SHLoadIndirectString(&HSTRING::from(&name), &mut buf, None) };
    let name = text(&buf);
    Ok((loaded.is_ok() && !name.is_empty()).then_some(name))
}

/// A plain name, or where in the files of this very package it is, as `SHLoadIndirectString` wants
/// it. `None` for a place elsewhere.
fn name_source(package: &str, name: String) -> Option<String> {
    if name.starts_with('@') {
        let inside = name.strip_prefix("@{")?.strip_prefix(package)?;
        return inside.starts_with('?').then_some(name);
    }
    let Some(resource) = name.strip_prefix("ms-resource:") else {
        return Some(name);
    };
    let app = package.split('_').next()?;
    Some(match resource.strip_prefix("//") {
        Some(_) => format!("@{{{package}?{name}}}"),
        None => format!("@{{{package}?ms-resource://{app}/resources/{resource}}}"),
    })
}

fn set_disabled_time(key: &str, now: u64) -> Result<()> {
    let key = HSTRING::from(key);
    let data = Some(&now as *const u64 as *const _);
    let name = w!("LastDisabledTime");
    // SAFETY: `data` points to the 8 bytes of `now`.
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, name, REG_QWORD.0, data, 8) }.ok()
}

// ---- Command to file ----

/// The program a command line starts, or the DLL it loads through `rundll32`. `None` if there is no
/// such file, or it was not looked for; see `Item::file`.
pub(crate) fn file_of(command: &str) -> Option<PathBuf> {
    let command = expand(command);
    let (file, rest) = program(command.trim())?;
    let is_rundll = file
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("rundll32"));
    if is_rundll {
        let rest = rest.trim_start();
        let dll = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None => rest.split(',').next(),
        };
        if let Some(dll) = dll.and_then(|d| find(d.trim())) {
            return Some(dll);
        }
    }
    Some(file)
}

/// The file at the start of a command line, and what follows it. Without quotes a path with spaces
/// is ambiguous: the longest one that is a file.
pub(crate) fn program(command: &str) -> Option<(PathBuf, &str)> {
    if let Some(quoted) = command.strip_prefix('"') {
        let (file, rest) = quoted.split_once('"').unwrap_or((quoted, ""));
        return Some((find(file.trim())?, rest));
    }
    // shortcut: more than 64 spaces are not tried from the end, so that a long one cannot keep the
    // disk busy; a real path has fewer.
    let ends = command.match_indices(' ').map(|(i, _)| i).take(64);
    let mut ends: Vec<_> = ends.chain([command.len()]).collect();
    ends.reverse();
    let mut tries = ends.into_iter();
    tries.find_map(|end| Some((find(&command[..end])?, &command[end..])))
}

/// Looks for one file, with `.exe` added if need be. A bare name is only looked for in Windows' own
/// folders. shortcut: not in PATH and "App Paths"; add them if such entries turn up.
fn find(path: &str) -> Option<PathBuf> {
    let path = path.strip_prefix(r"\??\").unwrap_or(path);
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    let bare = !path.contains(['\\', '/', ':']);
    let folders: &[&str] = if bare {
        &[r"%SystemRoot%\System32\", r"%SystemRoot%\"]
    } else {
        &[""]
    };
    let names = folders.iter().map(|f| expand(f) + path);
    let names = names.flat_map(|n| [n.clone(), n + ".exe"]);
    names.map(PathBuf::from).find(|p| is_awake(p) && is_file(p))
}

/// Not one on the network, wherever a link leads.
fn is_file(path: &Path) -> bool {
    match path.to_str().map(open::look) {
        Some(Ok(md)) => md.is_file(),
        // There is something, such as the alias of a Store app.
        Some(Err(e)) => !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::Unsupported),
        None => false,
    }
}

/// A full path on a drive in this PC that is not asleep. Network paths are never touched: that could
/// take minutes, and would sign us in at whatever computer the entry names.
pub(crate) fn is_awake(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    let [letter, b':', b'\\', ..] = *bytes else {
        return false;
    };
    if !letter.is_ascii_alphabetic() {
        return false;
    }
    let letter = char::from(letter);
    let root = HSTRING::from(format!(r"{letter}:\"));
    let volume = HSTRING::from(format!(r"\\.\{letter}:"));
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let none = FILE_FLAGS_AND_ATTRIBUTES(0);
    // SAFETY: the texts live until the end; the handle is closed once.
    unsafe {
        if GetDriveTypeW(&root) != 3 {
            return false; // 3: DRIVE_FIXED
        }
        // Asks for no access, which does not wake it.
        let Ok(h) = CreateFileW(&volume, 0, share, None, OPEN_EXISTING, none, None) else {
            return false;
        };
        let h = Owned::new(h);
        let mut on = Default::default();
        !GetDevicePowerState(*h, &mut on).as_bool() || on.as_bool()
    }
}

/// Puts in the values of `%NAMES%`. An unknown one stays, as with Windows.
pub(crate) fn expand(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('%') {
        out += before;
        let value = after.split_once('%').and_then(|(name, after)| {
            let ok = !name.is_empty() && !name.contains(['=', '\0']);
            Some((std::env::var(name).ok().filter(|_| ok)?, after))
        });
        match value {
            Some((value, after)) => {
                out += &value;
                rest = after;
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

/// COM for the calling thread, for as long as this lives. A thread that has another kind already
/// keeps it, and that serves as well.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn start() -> Com {
        // SAFETY: undone in `drop`, on the same thread, only if it succeeded.
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: the other half of `start`.
            unsafe { CoUninitialize() }
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::TaskScheduler::{TASK_CREATE, TASK_LOGON_INTERACTIVE_TOKEN};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    use super::*;
    use crate::setup::task;
    use crate::single::is_elevated;

    const NAME: &str = "TaskControl.Test";

    fn windir() -> String {
        std::env::var("SystemRoot").unwrap()
    }

    #[test]
    fn records_as_windows_writes_them() {
        for (byte, on) in [(2, true), (3, false), (6, true), (7, false), (0, true)] {
            assert_eq!(is_on(Some(&[byte; 12])), on, "{byte}");
        }
        assert!(is_on(None) && is_on(Some(&[])));

        // 1 January 2026, 00:00 UTC, as FILETIME.
        let (now, time) = (1_767_225_600, 134_116_992_000_000_000u64.to_le_bytes());
        for (old, off, on) in [
            (None, 3, 2),
            (Some(2), 3, 2),
            (Some(3), 3, 2),
            (Some(6), 7, 6),
            (Some(7), 7, 6),
        ] {
            let old = old.map(|b| [b; 12]);
            let old = old.as_ref().map(|o| &o[..]);
            let new = record(old, false, now);
            assert_eq!(
                (new[0], &new[1..4], &new[4..]),
                (off, &[0; 3][..], &time[..])
            );
            assert!(!is_on(Some(&new)));
            let back = record(Some(&new), true, now);
            assert_eq!((back[0], &back[1..]), (on, &[0; 11][..]));
            assert!(is_on(Some(&back)));
        }
    }

    #[test]
    fn command_to_file() {
        let dir = std::env::temp_dir().join(format!("tc startup {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("my app.exe");
        std::fs::write(&exe, "").unwrap();
        let (e, dir_text) = (exe.display(), dir.display());
        let system = format!(r"{}\System32", windir());
        let cmd = format!(r"{system}\cmd.exe");
        let shell = format!(r"{system}\shell32.dll");
        for (command, file) in [
            (
                format!("\"{e}\" --quiet \"a b\""),
                Some(exe.display().to_string()),
            ),
            (format!("{e} --quiet /x"), Some(exe.display().to_string())),
            (
                format!("{dir_text}\\my app -x"),
                Some(exe.display().to_string()),
            ),
            (r"%windir%\System32\cmd.exe /c x".into(), Some(cmd.clone())),
            (
                r"\??\%SystemRoot%\System32\cmd.exe".into(),
                Some(cmd.clone()),
            ),
            ("cmd /c start x".into(), Some(cmd)),
            (
                "rundll32.exe shell32.dll,Control_RunDLL x".into(),
                Some(shell.clone()),
            ),
            (format!("rundll32 \"{shell}\",Control_RunDLL"), Some(shell)),
            (format!(r"{dir_text}\gone.exe -x"), None),
            (r"\\127.0.0.1\none\x.exe".into(), None),
            (r"\\?\C:\Windows\System32\cmd.exe".into(), None),
            ("\"".into(), None),
            (String::new(), None),
            ("a ".repeat(16_000), None),
        ] {
            let found = file_of(&command).map(|f| f.display().to_string().to_lowercase());
            assert_eq!(found, file.map(|f| f.to_lowercase()), "{command:.80}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn variables() {
        let w = windir();
        assert_eq!(expand("%SystemRoot%|%systemroot%"), format!("{w}|{w}"));
        for same in [
            "",
            "%",
            "100%",
            "%%",
            "%no such name%",
            "%=C:%",
            "50% of %x",
        ] {
            assert_eq!(expand(same), same);
        }
        assert_eq!(expand("5%SystemRoot%"), format!("5{w}"));
        assert_eq!(expand("%no%SystemRoot%"), format!("%no{w}"));
    }

    #[test]
    fn a_host_does_not_vouch_for_what_it_runs() {
        let raw = |command: &str| Raw {
            id: "x".into(),
            name: "My\u{202e} entry".into(),
            command: command.into(),
            enabled: true,
            locked: None,
        };
        let it = item(&Source::RunUser, raw("cmd.exe /c  c:\\evil.exe"));
        assert_eq!((&*it.name, &*it.publisher), ("My entry", ""));
        assert_eq!(it.command, "cmd.exe /c c:\\evil.exe");
        assert!(it.file.is_some());
        let own = item(&Source::RunUser, raw("svchost.exe"));
        assert!(own.name != "My entry" && !own.publisher.is_empty());
        assert_eq!(item(&Source::Task, raw("svchost.exe")).name, "My entry");
    }

    #[test]
    fn only_our_own_task_is_left_out() {
        let (id, run) = (r"\Task Control Test", format!("\"{EXE}\""));
        assert!(is_own(id, &run));
        assert!(!is_own(id, &format!("{run} /x")) && !is_own(id, r#""C:\x.exe""#));
        assert!(!is_own(r"\Other", &run) && !is_own(r"\Folder\Task Control Test", &run));
    }

    #[test]
    fn store_packages() {
        let f = "Maker.App_abc123";
        assert!(in_family("Maker.App_1.2.3.4_x64__abc123", f));
        assert!(in_family("Maker.App_1.2.3.4_neutral_neutral_abc123", f));
        assert!(!in_family(
            "Maker.App_1.2.3.4_neutral_split.scale-100_abc123",
            f
        ));
        assert!(!in_family("Maker.App2_1.2.3.4_x64__abc123", f));
        assert!(!in_family("Maker.App_1.2.3.4_x64__abc124", f));
        assert!(!in_family("odd", "odd"));
        let p = "Maker.App_1.2.3.4_x64__abc123";
        for (name, source) in [
            ("My App", Some("My App")),
            (
                "ms-resource:Name",
                Some("@{Maker.App_1.2.3.4_x64__abc123?ms-resource://Maker.App/resources/Name}"),
            ),
            (
                "ms-resource://Maker.App/a/b",
                Some("@{Maker.App_1.2.3.4_x64__abc123?ms-resource://Maker.App/a/b}"),
            ),
            (
                "@{Maker.App_1.2.3.4_x64__abc123?ms-resource://x}",
                Some("@{Maker.App_1.2.3.4_x64__abc123?ms-resource://x}"),
            ),
            (r"@\\server\x.dll,-1", None),
            ("@{Other_1?ms-resource://x}", None),
        ] {
            assert_eq!(name_source(p, name.into()).as_deref(), source);
        }
        assert_eq!(store_state(Some(2)), (true, None));
        assert_eq!(store_state(Some(3)), (false, Some(POLICY)));
        assert!(store_state(Some(9)).1.is_some() && store_state(None).1.is_some());
    }

    /// In a process of its own: the first list loads parts of Windows that keep about 100 handles,
    /// and other tests here count them.
    #[test]
    fn list_is_complete_and_stable() {
        crate::recorder::in_child("system::startup::tests::child_list");
    }

    /// Reads only.
    #[test]
    #[ignore = "run in a child process by list_is_complete_and_stable"]
    fn child_list() {
        let start = std::time::Instant::now();
        let items = list().unwrap();
        let time = start.elapsed();
        let count = |s: &Source| items.iter().filter(|i| i.source == *s).count();
        println!(
            "{time:?}: {:?}",
            SOURCES.each_ref().map(|s| (s.clone(), count(s)))
        );
        assert_eq!(list().unwrap(), items);
        let handles = || {
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let before = handles();
        for _ in 0..10 {
            list().unwrap();
        }
        assert!(
            handles() <= before + 5,
            "{before} handles, then {}",
            handles()
        );
        for (source, root, key) in [
            (Source::RunUser, Root::User, RUN),
            (Source::RunMachine, Root::Machine, RUN),
            (Source::RunMachine32, Root::Machine, RUN32),
        ] {
            for name in reg::values(root, key).unwrap() {
                let empty =
                    matches!(reg::text(root, key, &name), Ok(Some(t)) if t.trim().is_empty());
                let n = items.iter().filter(|i| i.source == source && i.id == name);
                assert_eq!(n.count(), usize::from(!empty));
            }
        }
        for i in &items {
            assert!(!i.name.is_empty() && !i.command.is_empty());
            assert_eq!(
                items
                    .iter()
                    .filter(|o| (&o.source, &o.id) == (&i.source, &i.id))
                    .count(),
                1
            );
        }
        assert!(set(&Source::RunUser, "TaskControl.NoSuchEntry", false).is_err());
    }

    const TEST_FAMILY: &str = "TaskControl.Test_abc123";
    const TEST_PACKAGE: &str = "TaskControl.Test_1.0.0.0_x64__abc123";

    fn test_link() -> PathBuf {
        let data = std::env::var("ProgramData").unwrap();
        Path::new(&data).join(r"Microsoft\Windows\Start Menu\Programs\StartUp\TaskControl.Test.lnk")
    }

    /// Takes away everything the test made, also after a failure.
    struct Cleanup;

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let mut left = Vec::new();
            for (root, key) in [
                (Root::User, RUN),
                (Root::Machine, RUN),
                (Root::Machine, RUN32),
            ] {
                left.extend(reg::delete_value(root, key, NAME).err());
            }
            for s in &SOURCES[..5] {
                let (root, key) = approved(s).unwrap();
                for name in [NAME, "TaskControl.Test.lnk"] {
                    left.extend(reg::delete_value(root, &key, name).err());
                }
            }
            for key in [
                format!(r"{STORE}\{TEST_FAMILY}"),
                format!(r"{PACKAGES}\{TEST_PACKAGE}"),
            ] {
                left.extend(reg::delete_key(Root::User, &key).err());
            }
            let _ = std::fs::remove_file(test_link());
            let _com = Com::start();
            let _ = unsafe { root_folder().unwrap().DeleteTask(&NAME.into(), 0) };
            left.extend(task::remove().err());
            println!("cleaned up, failed: {left:?}");
        }
    }

    fn state(source: &Source, id: &str) -> Item {
        let mut items = list().unwrap();
        items.retain(|i| i.source == *source && i.id == id);
        assert_eq!(items.len(), 1, "{source:?} {id}");
        items.remove(0)
    }

    /// Off and on again; the same once more changes nothing.
    fn switch(source: Source, id: &str) {
        assert_eq!(state(&source, id).locked, None);
        for on in [false, false, true, true, false] {
            set(&source, id, on).unwrap();
            assert_eq!(state(&source, id).enabled, on, "{source:?}");
        }
    }

    #[test]
    #[ignore = "needs admin; changes startup entries with test names"]
    fn admin_startup_switch() {
        if !is_elevated() {
            println!("skipped: needs administrator rights");
            return;
        }
        let _cleanup = Cleanup;
        let _com = Com::start();
        let run = r#""C:\TaskControl.Test\none.exe" /x"#;
        for (source, root, key) in [
            (Source::RunUser, Root::User, RUN),
            (Source::RunMachine, Root::Machine, RUN),
            (Source::RunMachine32, Root::Machine, RUN32),
        ] {
            reg::create(root, key, false).unwrap();
            reg::set_text(root, key, NAME, run).unwrap();
            let it = state(&source, NAME);
            assert_eq!((&*it.name, &*it.command, it.enabled), (NAME, run, true));
            switch(source.clone(), NAME);
            let (root, key) = approved(&source).unwrap();
            let kept = reg::bytes(root, &key, NAME).unwrap().unwrap();
            println!("{source:?}: record of off {kept:02x?}");
            assert_eq!((kept.len(), kept[0]), (12, 3));
            reg::set_bytes(root, &key, NAME, &[6; 12]).unwrap();
            assert!(state(&source, NAME).enabled);
            set(&source, NAME, false).unwrap();
            assert_eq!(reg::bytes(root, &key, NAME).unwrap().unwrap()[0], 7);
            // Something odd in one entry: it is listed, cannot be switched and hides nothing.
            reg::delete_value(root, &key, NAME).unwrap();
            reg::set_number(root, &key, NAME, 3).unwrap();
            assert_eq!(state(&source, NAME).locked, Some(BAD_RECORD));
            assert!(set(&source, NAME, false).is_err());
        }
        reg::set_number(Root::User, RUN, NAME, 1).unwrap();
        assert_eq!(state(&Source::RunUser, NAME).locked, Some(BAD_ENTRY));

        let link = test_link();
        unsafe {
            let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            l.SetPath(w!(r"C:\Windows\System32\cmd.exe")).unwrap();
            l.SetArguments(w!("/c rem")).unwrap();
            let f: IPersistFile = l.cast().unwrap();
            f.Save(&HSTRING::from(link.as_path()), true).unwrap();
        }
        let id = "TaskControl.Test.lnk";
        let it = state(&Source::FolderCommon, id);
        assert_eq!(
            it.command.to_lowercase(),
            r#""c:\windows\system32\cmd.exe" /c rem"#
        );
        assert_eq!(it.name, NAME);
        switch(Source::FolderCommon, id);

        let xml = r#"<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>
<Settings><Hidden>true</Hidden></Settings>
<Actions><Exec><Command>C:\TaskControl.Test\none.exe</Command><Arguments>/x</Arguments></Exec></Actions></Task>"#;
        let none = VARIANT::default();
        let kind = TASK_LOGON_INTERACTIVE_TOKEN;
        let (name, xml) = (NAME.into(), xml.into());
        let root = root_folder().unwrap();
        unsafe { root.RegisterTask(&name, &xml, TASK_CREATE.0, &none, &none, kind, &none) }
            .unwrap();
        let id = r"\TaskControl.Test";
        let it = state(&Source::Task, id);
        assert_eq!((&*it.name, &*it.command, it.enabled), (NAME, run, true));
        switch(Source::Task, id);

        let user = Root::User;
        // Our own is there and left out.
        task::register(true).unwrap();
        assert!(task::state().unwrap().unwrap().at_logon);
        let own = r"\Task Control Test";
        assert!(!list().unwrap().iter().any(|i| i.id == own));
        assert!(set(&Source::Task, own, false).is_err());
        println!("our own task is there and not in the list");

        let package = format!(r"{PACKAGES}\{TEST_PACKAGE}");
        reg::create(user, &package, false).unwrap();
        reg::set_text(user, &package, "DisplayName", "Test app").unwrap();
        let id = format!(r"{TEST_FAMILY}\Start");
        let key = format!(r"{STORE}\{id}");
        reg::create(user, &key, false).unwrap();
        reg::set_number(user, &key, "State", 2).unwrap();
        assert_eq!(state(&Source::Store, &id).name, "Test app");
        switch(Source::Store, &id);
        assert_eq!(reg::number(user, &key, "State").unwrap(), Some(1));
        assert!(reg::values(user, &key)
            .unwrap()
            .contains(&"LastDisabledTime".into()));
        reg::set_number(user, &key, "State", 4).unwrap();
        assert!(set(&Source::Store, &id, false).is_err());
    }
}
