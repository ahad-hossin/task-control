//! Moves finds to the Recycle Bin, removes registry entries after saving them, and puts them back.
//!
//! Two hands do it. Ours has administrator rights and is only for what the entry of the machine
//! names. The other is our helper with the rights of the desktop user: for everything of that user,
//! and for all that an entry of that user names.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{implement, Owned, Ref, Result as WinResult, BOOL, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_ABORT, GENERIC_WRITE, HANDLE, HWND, LPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW, CREATE_NEW,
    DELETE, FILE_ATTRIBUTE_HIDDEN, FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_NONE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess, CREATE_NO_WINDOW};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, SHQueryRecycleBinW, FOFX_EARLYFAILURE,
    FOFX_NOCOPYHOOKS, FOFX_RECYCLEONDELETE, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI,
    FOF_WANTNUKEWARNING, SHQUERYRBINFO, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId,
};

use super::guard::{is_gone, World};
use super::keys;
use super::run::{self, hex, own_args, start_helper, Desk, FORGET, RECYCLE};
use super::{App, Hive, Outcome, What};
use crate::lang;
use crate::place;
use crate::reg::{self, Root};
use crate::setup::leftovers;
use crate::single::{self, real_path, same_path, wide, Sd};
use crate::system::{locks, services};

type Done<T = ()> = Result<T, String>;

/// Registry entries that were removed, in a folder that only administrators can change.
#[derive(Clone, PartialEq, Debug)]
pub struct Backup {
    /// Name of the file in that folder.
    pub file: String,
    pub app: String,
    pub time: i64,
}

/// Removes `ticked`, each after another look at whether it may go. `again` fails once the app is
/// installed again: then nothing more goes. `progress` gets how many are through and of how many;
/// false stops before the next one.
pub fn remove(
    desk: &Desk,
    app: &App,
    ticked: &[What],
    again: &dyn Fn() -> Result<(), String>,
    progress: &mut dyn FnMut(u32, u32) -> bool,
) -> Outcome {
    let job = Job {
        desk,
        app,
        look: &|| World::read(desk, app),
        again,
        save: &|text| save_in(&backup_folder()?, text),
        bin: &|path, ours| to_bin(desk, path, ours),
    };
    job.run(ticked, progress)
}

const NOT_TO_BIN: &str = n!("It does not fit in the Recycle Bin. Delete it yourself in Explorer.");
const LOST: &str = n!("Windows deleted it for good instead of moving it to the Recycle Bin.");
const STOPPED: &str = n!("You stopped before it.");
/// What was read about the PC is good for this long.
const FRESH: Duration = Duration::from_secs(10);
/// One item, with looking at how large it is.
const LONGEST: Duration = Duration::from_secs(5 * 60);

/// Everything that touches the PC, so that tests can stay in their own folder.
struct Job<'a> {
    desk: &'a Desk,
    app: &'a App,
    look: &'a dyn Fn() -> World,
    again: &'a dyn Fn() -> Done,
    /// Saves registry entries and returns the name of the file.
    save: &'a dyn Fn(&str) -> Done<String>,
    /// Moves a path to the Recycle Bin, with our own rights or those of the user.
    bin: &'a dyn Fn(&Path, bool) -> i32,
}

impl Job<'_> {
    fn run(&self, ticked: &[What], progress: &mut dyn FnMut(u32, u32) -> bool) -> Outcome {
        let mut out = Outcome::default();
        let entry = self.app.entry(&self.desk.sid);
        let is_entry = |w: &What| {
            matches!((w, &entry), (What::Key(h, k), Some((eh, ek)))
            if h == eh && k.eq_ignore_ascii_case(ek))
        };
        // Services first: their files are free then. The entry of the app last: without it nobody
        // would find the rest again.
        let rank = |w: &What| match w {
            What::Service(_) => 0,
            What::Folder(_) | What::File(_) => 1,
            What::Value(..) => 2,
            _ if is_entry(w) => 4,
            What::Key(..) => 3,
        };
        let mut all: Vec<&What> = Vec::new();
        for what in ticked {
            if !all.contains(&what) {
                all.push(what);
            }
        }
        all.sort_by_key(|w| rank(w));

        let entries: Vec<&What> = all.iter().filter(|w| rank(w) != 1).copied().collect();
        let parts: Done<Vec<String>> = entries.iter().map(|w| keys::part(w)).collect();
        let saved = parts.and_then(|parts| {
            if parts.iter().any(|p| !p.is_empty()) {
                out.backup = Some((self.save)(&keys::file(&self.app.name, &parts)?)?);
            }
            Ok(parts)
        });

        let of = all.len() as u32;
        let (mut world, mut read) = ((self.look)(), Instant::now());
        let mut again = Ok(());
        for (i, what) in all.into_iter().enumerate() {
            if !progress(i as u32, of) {
                out.kept.push((what.clone(), lang::get(STOPPED).into()));
                continue;
            }
            if read.elapsed() > FRESH {
                (world, read) = ((self.look)(), Instant::now());
            }
            again = again.and_then(|()| (self.again)());
            if let Err(why) = &again {
                out.kept.push((what.clone(), why.clone()));
                continue;
            }
            let done = match what {
                What::Folder(path) | What::File(path) => self.file(what, path, &world, &mut out),
                _ if is_entry(what) && self.app.folder.as_deref().is_some_and(is_there) => {
                    Err(t!("The folder of the app is still there.").into())
                }
                _ => saved.clone().and_then(|parts| {
                    let part = entries.iter().position(|w| *w == what).map(|i| &parts[i]);
                    let gone = self.entry(what, part.map_or("", |p| p), &world)?;
                    out.entries += u32::from(gone);
                    Ok(())
                }),
            };
            if let Err(why) = done {
                out.kept.push((what.clone(), why));
            }
        }
        progress(of, of);
        out
    }

    fn file(&self, what: &What, path: &Path, world: &World, out: &mut Outcome) -> Done {
        if !is_there(path) {
            return Ok(()); // with something above it, or by somebody else
        }
        let ours = world.with_our_rights(path);
        let (bytes, _) = size(path, 200_000, Duration::from_secs(10));
        // Held before the last look, so that what is looked at is what goes.
        let held = ours.then(|| hold_above(path)).transpose()?;
        world.may_remove(what).map_err(lang::get)?;
        let code = (self.bin)(path, ours);
        drop(held);
        // Only this counts, not what the other process says.
        if !is_there(path) {
            out.files += 1;
            out.bytes += bytes;
            return if code == GONE_FOR_GOOD {
                Err(lang::get(LOST).into())
            } else {
                Ok(())
            };
        }
        if code == NO_BIN {
            return Err(lang::get(NOT_TO_BIN).into());
        }
        Err(match locks::find(path) {
            Ok(found) if !found.holders.is_empty() => {
                let mut names: Vec<_> = found.holders.iter().map(|h| h.name.as_str()).collect();
                names.dedup();
                names.truncate(3);
                tf!("Open in {programs}.", programs = names.join(", "))
            }
            _ => t!("Windows did not move it.").into(),
        })
    }

    /// True: it was there and is gone. `saved`: how it was when it was saved.
    fn entry(&self, what: &What, saved: &str, world: &World) -> Done<bool> {
        let there = || -> Done<bool> {
            Ok(match what {
                What::Key(hive, key) => keys::read(hive, key)?.is_some(),
                What::Value(hive, key, name) => keys::read_value(hive, key, name)?.is_some(),
                What::Service(id) => services::list()
                    .map_err(|e| e.message())?
                    .iter()
                    .any(|s| s.id == *id),
                _ => false,
            })
        };
        if !there()? {
            return Ok(false);
        }
        world.may_remove(what).map_err(lang::get)?;
        if keys::part(what)? != saved {
            return Err(t!("It changed while the rest was removed, so its backup is old.").into());
        }
        match what {
            What::Service(id) => {
                services::delete(id)?;
                // Somebody has it open still.
                if there()? {
                    return Err(format!("{}.", lang::get(keys::RESTART)));
                }
            }
            What::Key(Hive::Machine, key) => keys::delete(&Hive::Machine, key)?,
            What::Value(Hive::Machine, key, name) => {
                keys::delete_value(&Hive::Machine, key, name)?;
            }
            // What is in the hive of a user goes with the rights of that user.
            What::Key(_, key) => self.forget(&[&hex(key)])?,
            What::Value(_, key, name) => self.forget(&[&hex(key), &hex(name)])?,
            What::Folder(_) | What::File(_) => {}
        }
        if there()? {
            return Err(t!("Windows did not remove it.").into());
        }
        Ok(true)
    }

    fn forget(&self, what: &[&str]) -> Done {
        let job: Vec<&str> = std::iter::once(FORGET)
            .chain(what.iter().copied())
            .collect();
        let (_, helper) = start_helper(self.desk, &job)?;
        run::wait(&helper, Duration::from_secs(30)).ok_or(t!("It took too long."))?;
        Ok(())
    }
}

/// Also if Windows does not say, or its drive is away: then it is not known to be gone.
fn is_there(path: &Path) -> bool {
    !is_gone(path)
}

/// Bytes in a file or folder, through no link. False: not all was counted.
pub(super) fn size(path: &Path, most: u32, longest: Duration) -> (u64, bool) {
    let begun = Instant::now();
    let (mut bytes, mut files, mut all) = (0, 0, true);
    let mut left = vec![path.to_path_buf()];
    while let Some(path) = left.pop() {
        files += 1;
        if files > most || begun.elapsed() > longest {
            return (bytes, false);
        }
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_attributes() & 0x400 != 0 => {} // a link
            Ok(m) if m.is_dir() => match fs::read_dir(&path) {
                Ok(inside) => {
                    for entry in inside {
                        match entry {
                            Ok(entry) => left.push(entry.path()),
                            Err(_) => all = false,
                        }
                    }
                }
                Err(_) => all = false,
            },
            Ok(m) => bytes += m.len(),
            Err(_) => all = false,
        }
    }
    (bytes, all)
}

// ---- The saved entries ----

/// Only administrators can use it: what is in it is written to the registry again with our rights.
fn backup_folder() -> Done<PathBuf> {
    let failed = |_| t!("The registry entries could not be saved: the data folder is not safe");
    let data = place::given().unwrap_or_else(place::current);
    let _held = single::ours(&data).map_err(failed)?;
    let dir = data.join(leftovers::REMOVED_DIR);
    single::private_folder(&dir).map_err(failed)?;
    Ok(dir)
}

/// The name that `save_in` gives: time and number.
pub(crate) fn is_backup(name: &str) -> bool {
    time_of(name).is_some()
}

fn time_of(name: &str) -> Option<i64> {
    let (time, count) = name.strip_suffix(".reg")?.split_once(' ')?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (number(time) && number(count)).then(|| time.parse().ok())?
}

fn save_in(dir: &Path, text: &str) -> Done<String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs());
    let name = (1..1000).map(|n| format!("{now} {n}.reg")); // lang: no
    let name = name
        .into_iter()
        .find(|n| dir.join(n).try_exists().is_ok_and(|there| !there));
    let name = name.ok_or(t!("The registry entries could not be saved."))?;
    write_new(&dir.join(&name), text)?;
    Ok(name)
}

/// Newest first.
pub fn backups() -> Vec<Backup> {
    backup_folder().map_or_else(|_| Vec::new(), |dir| backups_in(&dir))
}

fn backups_in(dir: &Path) -> Vec<Backup> {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut all: Vec<Backup> = files
        .filter_map(|f| {
            let file = f.file_name().into_string().ok()?;
            let time = time_of(&file)?;
            // The name is in the first lines.
            let mut start = Vec::new();
            File::open(f.path())
                .ok()?
                .take(4096)
                .read_to_end(&mut start)
                .ok()?;
            let app = keys::saved_app(&from_units(&start)?)?.to_string();
            Some(Backup { file, app, time })
        })
        .collect();
    all.sort_by(|a, b| (b.time, &b.file).cmp(&(a.time, &a.file)));
    all
}

fn from_units(bytes: &[u8]) -> Option<String> {
    let units: Vec<u16> = bytes
        .as_chunks()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect();
    Some(String::from_utf16_lossy(units.strip_prefix(&[0xfeff])?))
}

/// Imports the entries again. A service works after the next restart.
pub fn put_back(b: &Backup) -> Result<(), String> {
    if !is_backup(&b.file) {
        return Err(t!("There is no such file.").into());
    }
    put_back_from(&backup_folder()?.join(&b.file))
}

fn put_back_from(file: &Path) -> Done {
    let bytes = fs::read(file)
        .map_err(|e| format!("{} {e}", t!("The saved entries could not be read.")))?;
    let text = from_units(&bytes).ok_or(t!("The saved entries are damaged."))?;
    keys::restore(&text)
}

// ---- Files ----

/// Keeps the folders above something where and what they are: while a file of ours is open in the
/// lowest, none can be renamed, or be turned into a link, since for that it has to be empty.
struct Held(#[allow(dead_code)] Owned<HANDLE>);

/// Nobody but administrators can open the file. The owner is whoever Windows makes it.
const HELD_SDDL: &str = "D:P(A;;FA;;;BA)(A;;FA;;;SY)";

fn hold_above(path: &Path) -> Done<Held> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let failed = t!("The folder it is in cannot be held in place");
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!("~taskcontrol-{}-{count}.tmp", std::process::id());
    let file = path.parent().ok_or(failed)?.join(name);
    let sd = Sd::parse(HELD_SDDL).ok_or(failed)?;
    let name = wide(&file);
    // SAFETY: `name` ends with NUL, and `sd` outlives the call.
    let held = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_WRITE.0 | DELETE.0,
            FILE_SHARE_NONE,
            Some(&sd.attributes()),
            CREATE_NEW,
            FILE_ATTRIBUTE_HIDDEN | FILE_FLAG_DELETE_ON_CLOSE,
            None,
        )
        .map(|h| Owned::new(h))
        .map_err(|e| format!("{failed}. {}", e.message().trim_end()))?
    };
    // Where the file really is, whatever links there were when it was made.
    if !real_path(*held).is_some_and(|real| same_path(&real, &file)) {
        return Err(failed.into());
    }
    Ok(Held(held))
}

/// Exit codes of `recycle`.
const RECYCLED: i32 = 0;
const FAILED: i32 = 1;
const NO_BIN: i32 = 2;
const GONE_FOR_GOOD: i32 = 3;

/// Moves it with a process of its own, so that extensions of other programs stay out of ours.
fn to_bin(desk: &Desk, path: &Path, ours: bool) -> i32 {
    let Some(path) = path.to_str().map(hex) else {
        return FAILED;
    };
    let job = [RECYCLE, &path];
    let mut own = None;
    let helper = if ours {
        let exe = std::env::current_exe();
        let child = exe.and_then(|exe| {
            Command::new(exe)
                .args(own_args(&job))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0)
                .spawn()
        });
        let Ok(child) = child else { return FAILED };
        HANDLE(own.insert(child).as_raw_handle())
    } else {
        match start_helper(desk, &job) {
            Ok((_, process)) => {
                let code = run::wait(&process, LONGEST);
                if code.is_none() {
                    // SAFETY: the handle is open.
                    let _ = unsafe { TerminateProcess(*process, FAILED as u32) };
                }
                return code.map_or(FAILED, |c| c as i32);
            }
            Err(_) => return FAILED,
        }
    };
    let code = run::wait(&helper, LONGEST);
    if let (None, Some(child)) = (code, &mut own) {
        let _ = child.kill();
    }
    code.map_or(FAILED, |c| c as i32)
}

/// Whether the bin of this drive has room, without anything older having to go for it. Windows says
/// nothing when it deletes for good instead: neither before, whatever its documentation, nor after.
fn bin_has_room(path: &Path) -> bool {
    let ask = || -> Option<bool> {
        let text = path.to_str()?;
        // Windows cannot keep an item with a longer name.
        if text.encode_utf16().count() > 240 {
            return Some(false);
        }
        let root = HSTRING::from(text.get(..3)?);
        let policy = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
        for place in [Root::Machine, Root::User] {
            for name in ["NoRecycleFiles", "RecycleBinSize"] {
                // The second is a limit in percent: rare, so it is not worked out.
                if reg::number(place, policy, name)
                    .ok()?
                    .is_some_and(|n| n != 0)
                {
                    return Some(false);
                }
            }
        }
        let mut volume = [0u16; 64];
        let (mut total, mut used) = (0, SHQUERYRBINFO::default());
        used.cbSize = size_of::<SHQUERYRBINFO>() as u32;
        // SAFETY: the buffers outlive the calls.
        unsafe {
            if GetDriveTypeW(&root) != 3 {
                return Some(false); // not a fixed one
            }
            GetVolumeNameForVolumeMountPointW(&root, &mut volume).ok()?;
            GetDiskFreeSpaceExW(&root, None, Some(&mut total), None).ok()?;
            SHQueryRecycleBinW(&root, &mut used).ok()?;
        }
        let volume = String::from_utf16_lossy(&volume);
        let id = volume.split_once('{')?.1.split_once('}')?.0;
        const BIN: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket";
        let own = format!(r"{BIN}\Volume\{{{id}}}");
        for key in [BIN, &own] {
            if reg::number(Root::User, key, "NukeOnDelete")
                .ok()?
                .unwrap_or(0)
                != 0
            {
                return Some(false);
            }
        }
        let limit = reg::number(Root::User, &own, "MaxCapacity").ok()?;
        let limit = limit.map_or_else(|| usual_limit(total), |mb| u64::from(mb) << 20);
        let (bytes, all) = size(path, u32::MAX, Duration::from_secs(60));
        Some(all && fits(bytes, used.i64Size.try_into().ok()?, limit))
    };
    ask().unwrap_or(false)
}

/// What Windows gives the bin of a drive of this size: a tenth of the first 40 GB and a twentieth of
/// the rest.
fn usual_limit(total: u64) -> u64 {
    let first = total.min(40 << 30);
    first / 10 + (total - first) / 20
}

fn fits(bytes: u64, used: u64, limit: u64) -> bool {
    // A little less than all of it: Windows also counts its own notes.
    let limit = limit - limit / 50;
    used.checked_add(bytes).is_some_and(|all| all <= limit)
}

/// Ends this process as soon as it asks anything. The only question it can have is whether to delete
/// for good, and until that is answered nothing is deleted.
fn never_ask() {
    std::thread::spawn(|| loop {
        let mut asks = false;
        // SAFETY: `asks` outlives the call, which runs `is_question` on this thread.
        unsafe {
            let _ = EnumWindows(Some(is_question), LPARAM(&raw mut asks as isize));
            if asks {
                let _ = TerminateProcess(GetCurrentProcess(), NO_BIN as u32);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    });
}

unsafe extern "system" fn is_question(window: HWND, asks: LPARAM) -> BOOL {
    let (mut pid, mut class) = (0, [0u16; 16]);
    // SAFETY: `asks` is the variable of `never_ask`.
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == std::process::id() {
            let len = GetClassNameW(window, &mut class) as usize;
            // The class of every dialog of Windows. Seen or not: it is made before it is shown.
            *(asks.0 as *mut bool) |= String::from_utf16_lossy(&class[..len]) == "#32770";
        }
    }
    true.into()
}

/// Stops a deletion that Windows says would be for good. It does not say so when the item is too
/// large, so this alone is not enough: see `bin_has_room` and `never_ask`.
#[implement(IFileOperationProgressSink)]
struct OnlyToBin {
    refused: Arc<AtomicBool>,
    /// Cleared when Windows says what it is in the bin.
    lost: Arc<AtomicBool>,
}

/// In the helper: moves one file or folder to the Recycle Bin, or leaves it as it is.
pub(super) fn recycle(path: &Path) -> i32 {
    if !bin_has_room(path) {
        return NO_BIN;
    }
    move_to_bin(path)
}

fn move_to_bin(path: &Path) -> i32 {
    never_ask();
    let lost = Arc::new(AtomicBool::new(true));
    let refused = Arc::new(AtomicBool::new(false));
    let run = || -> WinResult<bool> {
        // SAFETY: COM calls on this thread, which has COM until the process ends.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let work: IFileOperation =
                CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            work.SetOperationFlags(
                FOF_NO_UI
                    // Not the folder `x_files` of a page `x.htm`: nobody looked at that.
                    | FOF_NO_CONNECTED_ELEMENTS
                    | FOF_WANTNUKEWARNING
                    | FOFX_RECYCLEONDELETE
                    | FOFX_EARLYFAILURE
                    | FOFX_NOCOPYHOOKS,
            )?;
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let sink: IFileOperationProgressSink = OnlyToBin {
                refused: refused.clone(),
                lost: lost.clone(),
            }
            .into();
            work.DeleteItem(&item, &sink)?;
            work.PerformOperations()?;
            Ok(!work.GetAnyOperationsAborted()?.as_bool())
        }
    };
    let done = run();
    match (refused.load(Ordering::Relaxed), done) {
        (true, _) => NO_BIN,
        (false, Ok(true)) if lost.load(Ordering::Relaxed) => GONE_FOR_GOOD,
        (false, Ok(true)) => RECYCLED,
        _ => FAILED,
    }
}

impl IFileOperationProgressSink_Impl for OnlyToBin_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> WinResult<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.refused.store(true, Ordering::Relaxed);
            return Err(E_ABORT.into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: HRESULT,
        in_bin: Ref<IShellItem>,
    ) -> WinResult<()> {
        if in_bin.is_some() {
            self.lost.store(false, Ordering::Relaxed);
        }
        Ok(())
    }
    fn StartOperations(&self) -> WinResult<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> WinResult<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> WinResult<()> {
        Err(E_ABORT.into())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> WinResult<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> WinResult<()> {
        Err(E_ABORT.into())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> WinResult<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> WinResult<()> {
        Err(E_ABORT.into())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> WinResult<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> WinResult<()> {
        Err(E_ABORT.into())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> WinResult<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> WinResult<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> WinResult<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> WinResult<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> WinResult<()> {
        Ok(())
    }
}

// ---- The file with the registry entries ----

/// Writes it as `reg.exe` wants it, and reads it back.
pub(super) fn write_new(file: &Path, text: &str) -> Done {
    let failed =
        |e: std::io::Error| format!("{} {e}", t!("The registry entries could not be saved."));
    let units = std::iter::once(0xfeff).chain(text.encode_utf16());
    let bytes: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
    let mut f = OpenOptions::new();
    let mut f = f.write(true).create_new(true).open(file).map_err(failed)?;
    f.write_all(&bytes).map_err(failed)?;
    f.sync_all().map_err(failed)?;
    drop(f);
    if fs::read(file).map_err(failed)? != bytes {
        return Err(t!("The registry entries could not be saved: the file is not right").into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::uninstall::guard::tests::{app, make_link};
    use crate::uninstall::keys::tests::Lab as KeyLab;
    use crate::uninstall::Origin;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FileRenameInfoEx, SetFileInformationByHandle, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    use windows::Win32::System::Ioctl::{FSCTL_SET_REPARSE_POINT, FSCTL_SET_SPARSE};
    use windows::Win32::System::IO::DeviceIoControl;

    /// A folder for one test, with nothing else in it, gone at its end.
    pub(in super::super) struct Dir(pub PathBuf);

    impl Dir {
        pub fn new(name: &str) -> Dir {
            // `.claude/cache/scratch` on the PC this is made on.
            let temp = std::env::temp_dir();
            let scratch = temp.with_file_name("scratch");
            let base = if scratch.is_dir() { scratch } else { temp };
            let dir = base.join(format!("uninstall-{}-{name}", std::process::id()));
            // A run that was ended had the same process ID. Goes through no link.
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            // Without short names and links, as the guard wants it.
            let real = fs::canonicalize(&dir).unwrap();
            Dir(real.to_str().unwrap()[4..].into())
        }
        pub fn folder(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
        pub fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, name).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            // Goes through no link.
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open(path: &Path, access: u32, share: u32) -> std::io::Result<File> {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(share)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(path)
    }

    /// Makes an existing folder a junction to `to`, as `mklink /j` does after making it.
    pub(in super::super) fn make_junction(folder: &Path, to: &Path) -> WinResult<()> {
        let dir =
            open(folder, GENERIC_WRITE.0, 7).map_err(|_| windows::core::Error::from_thread())?;
        let target: Vec<u16> = format!(r"\??\{}", to.display()).encode_utf16().collect();
        let len = target.len() as u16 * 2;
        let mut data = Vec::new();
        data.extend(0xA000_0003u32.to_le_bytes());
        for n in [len + 12, 0, 0, len, len + 2, 0] {
            data.extend(n.to_le_bytes());
        }
        data.extend(target.iter().chain(&[0, 0]).flat_map(|u| u.to_le_bytes()));
        let h = HANDLE(dir.as_raw_handle());
        let from = Some(data.as_ptr().cast());
        // SAFETY: the length is that of `data`.
        unsafe {
            DeviceIoControl(
                h,
                FSCTL_SET_REPARSE_POINT,
                from,
                data.len() as u32,
                None,
                0,
                Some(&mut 0),
                None,
            )
        }
    }

    /// The kind of renaming that also replaces what is open.
    fn posix_rename(from: &Path, to: &Path) -> std::io::Result<()> {
        let dir = open(from, DELETE.0, 7)?;
        let to: Vec<u16> = to.to_str().unwrap().encode_utf16().collect();
        let mut info = vec![0u64; 3 + to.len() / 4 + 1];
        let bytes: *mut u8 = info.as_mut_ptr().cast();
        // SAFETY: the layout of FILE_RENAME_INFO: flags, handle, length, name.
        unsafe {
            bytes.cast::<u32>().write(1 | 2); // replace, POSIX
            bytes.add(16).cast::<u32>().write(to.len() as u32 * 2);
            std::ptr::copy_nonoverlapping(to.as_ptr(), bytes.add(20).cast(), to.len());
            SetFileInformationByHandle(
                HANDLE(dir.as_raw_handle()),
                FileRenameInfoEx,
                bytes.cast(),
                size_of_val(&info[..]) as u32,
            )
            .map_err(|_| std::io::Error::last_os_error())
        }
    }

    /// PF 3
    #[test]
    fn nothing_above_can_be_swapped_while_held() {
        let dir = Dir::new("held");
        let victim = dir.folder("victim");
        dir.folder("top/vendor");
        let app = dir.folder("top/vendor/app");
        let (top, vendor) = (dir.0.join("top"), dir.0.join("top/vendor"));
        fs::remove_dir(&app).unwrap();
        // First that these ways work at all, or the test says nothing.
        for from in [&top, &vendor] {
            let to = from.with_file_name("moved");
            posix_rename(from, &to).unwrap();
            posix_rename(&to, from).unwrap();
        }
        make_junction(&vendor, &victim).unwrap();
        fs::remove_dir(&vendor).unwrap();
        fs::create_dir(&vendor).unwrap();

        let held = hold_above(&app).unwrap();
        for from in [&top, &vendor] {
            let to = from.with_file_name("moved");
            assert!(fs::rename(from, &to).is_err(), "{from:?}");
            assert!(posix_rename(from, &to).is_err(), "{from:?}");
            assert!(make_junction(from, &victim).is_err(), "{from:?}");
            assert!(fs::remove_dir_all(from).is_err(), "{from:?}");
        }
        let ours = fs::read_dir(&vendor)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(fs::remove_file(&ours).is_err() && fs::rename(&ours, vendor.join("x")).is_err());
        assert!(posix_rename(&ours, &vendor.join("x")).is_err());
        // The thing itself can still go, which is what we hold it all for.
        fs::create_dir(&app).unwrap();
        fs::rename(&app, dir.0.join("gone")).unwrap();
        drop(held);
        assert_eq!(fs::read_dir(&vendor).unwrap().count(), 0);
        posix_rename(&vendor, &top.join("moved")).unwrap();
    }

    #[test]
    fn what_is_below_a_link_is_not_held() {
        let dir = Dir::new("held link");
        let victim = dir.folder("victim");
        let link = dir.folder("link");
        make_junction(&link, &victim).unwrap();
        assert!(hold_above(&link.join("app")).is_err());
        assert_eq!(fs::read_dir(&victim).unwrap().count(), 0);
        assert!(hold_above(&dir.0.join("not there/app")).is_err());
    }

    #[test]
    fn what_has_room_in_the_bin() {
        const GB: u64 = 1 << 30;
        // The limit that Windows wrote for a drive of 1,024,085,454,848 bytes: 50,880 MB.
        assert_eq!(usual_limit(1_024_085_454_848) >> 20, 50_880);
        assert_eq!(usual_limit(20 * GB), 2 * GB);
        assert_eq!(usual_limit(0), 0);
        assert!(fits(GB, 0, 2 * GB) && fits(0, 0, 0));
        assert!(!fits(2 * GB, 0, 2 * GB), "right at the limit");
        assert!(!fits(GB, GB, 2 * GB), "something older would have to go");
        assert!(!fits(u64::MAX, 1, u64::MAX) && !fits(1, 0, 0));
        // Never on a drive that has none, and never what is not there.
        assert!(!bin_has_room(Path::new(r"\\pc\share\x")) && !bin_has_room(Path::new("x")));
        assert!(!bin_has_room(&PathBuf::from(format!(
            r"C:\{}",
            "x".repeat(300)
        ))));
        let dir = Dir::new("room");
        assert!(!bin_has_room(&dir.0.join("not there")));
    }

    #[test]
    fn sizes_go_through_no_link() {
        let dir = Dir::new("sizes");
        let app = dir.folder("app");
        fs::write(app.join("a"), [0; 1000]).unwrap();
        fs::write(dir.folder("app/in").join("b"), [0; 500]).unwrap();
        fs::write(dir.folder("victim").join("c"), [0; 9000]).unwrap();
        make_junction(&dir.folder("app/link"), &dir.0.join("victim")).unwrap();
        let long = Duration::from_secs(10);
        assert_eq!(size(&app, 100, long), (1500, true));
        assert!(!size(&app, 2, long).1 && !size(&dir.0.join("not"), 9, long).1);
    }

    /// A PC of the test: what would go to the bin goes to the folder `bin`.
    struct Lab {
        dir: Dir,
        keys: KeyLab,
        app: App,
        desk: Desk,
    }

    impl Lab {
        fn new(name: &str, origin: Origin) -> Lab {
            let dir = Dir::new(name);
            dir.folder("bin");
            let folder = dir.folder(r"PF\Foo");
            dir.file(r"PF\Foo\foo.exe");
            let mut app = app(origin, "Foo", Some(folder));
            app.publisher = "TaskControlTest".into();
            Lab {
                dir,
                keys: KeyLab::new(name),
                app,
                desk: Desk {
                    sid: crate::single::user_sid().unwrap(),
                    donors: Vec::new(),
                },
            }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.dir.0.join(path)
        }

        fn run(&self, ticked: &[What], change: &dyn Fn(&mut World)) -> Outcome {
            self.run_with(
                ticked,
                change,
                &|path, _| self.move_to_bin(path),
                &mut |_, _| true,
            )
        }

        fn move_to_bin(&self, path: &Path) -> i32 {
            let to = self.at("bin").join(path.file_name().unwrap());
            i32::from(fs::rename(path, to).is_err())
        }

        fn run_with(
            &self,
            ticked: &[What],
            change: &dyn Fn(&mut World),
            bin: &dyn Fn(&Path, bool) -> i32,
            progress: &mut dyn FnMut(u32, u32) -> bool,
        ) -> Outcome {
            let look = || {
                let mut w = World::test(&self.dir.0, &self.app);
                change(&mut w);
                w
            };
            let job = Job {
                desk: &self.desk,
                app: &self.app,
                look: &look,
                again: &|| Ok(()),
                save: &|text| save_in(&self.at("bin"), text),
                bin,
            };
            job.run(ticked, progress)
        }
    }

    #[test]
    fn files_keys_and_what_is_kept() {
        let lab = Lab::new("removes", Origin::User);
        let data = lab.dir.folder(r"Local\TaskControlTest\Foo");
        fs::write(data.join("chat"), [0; 700]).unwrap();
        let link = lab.dir.file(r"Desktop\Foo.lnk");
        make_link(&link, &lab.at(r"PF\Gone\foo.exe"));
        let bytes = 700 + fs::metadata(&link).unwrap().len();
        let documents = lab.dir.folder("Documents");
        let hive = lab.keys.hive.clone();
        let key = lab.keys.top.clone();
        reg::set_text(Root::User, &key, "v", "x").unwrap();
        let ticked = [
            What::Key(hive.clone(), key.clone()),
            What::Folder(data.clone()),
            What::Folder(data.clone()),
            What::File(data.join("chat")), // goes with the one above it
            What::File(link.clone()),
            What::Folder(documents.clone()),
            What::Key(hive, r"Software\Microsoft\Foo".into()),
        ];
        let mut seen = Vec::new();
        let out = lab.run_with(
            &ticked,
            &|_| {},
            &|path, _| lab.move_to_bin(path),
            &mut |done, of| {
                seen.push((done, of));
                true
            },
        );
        assert_eq!((out.files, out.bytes, out.entries), (2, bytes, 1));
        assert!(!data.exists() && !link.exists() && documents.exists());
        assert!(!reg::exists(Root::User, &key).unwrap());
        assert_eq!(seen, (0..=6).map(|n| (n, 6)).collect::<Vec<_>>());
        // Of what was ticked against the rules everything is left, with a reason. The key is not
        // there, and that is no failure.
        assert_eq!(out.kept.len(), 1, "{:?}", out.kept);
        assert_eq!(out.kept[0].0, What::Folder(documents));

        // And back.
        let all = backups_in(&lab.at("bin"));
        assert_eq!(all.len(), 1);
        assert_eq!(
            (Some(&all[0].file), all[0].app.as_str()),
            (out.backup.as_ref(), "Foo")
        );
        assert!(all[0].time > 1_700_000_000);
        put_back_from(&lab.at("bin").join(&all[0].file)).unwrap();
        assert_eq!(
            reg::text(Root::User, &key, "v").unwrap().as_deref(),
            Some("x")
        );
    }

    /// What others write between the backup and the end is in no backup, and so it stays.
    #[test]
    fn what_changes_after_the_backup_stays() {
        let lab = Lab::new("changes", Origin::User);
        let key = lab.keys.top.clone();
        let what = [What::Key(lab.keys.hive.clone(), key.clone())];
        let run = |change: &dyn Fn()| {
            let bin = |path: &Path, _| lab.move_to_bin(path);
            lab.run_with(&what, &|_| {}, &bin, &mut |done, _| {
                if done == 0 {
                    change();
                }
                true
            })
        };
        reg::set_text(Root::User, &key, "v", "old").unwrap();
        let out = run(&|| reg::set_text(Root::User, &key, "v", "new").unwrap());
        assert_eq!((out.entries, out.kept.len()), (0, 1), "{out:?}");
        assert!(out.kept[0].1.contains("changed"));
        let now = reg::text(Root::User, &key, "v").unwrap();
        assert_eq!(now.as_deref(), Some("new"));
        // Not there when all was saved, and back again.
        keys::delete(&lab.keys.hive, &key).unwrap();
        let out = run(&|| {
            reg::create(Root::User, &key, false).unwrap();
        });
        assert_eq!((out.entries, out.kept.len()), (0, 1), "{out:?}");
        assert!(out.backup.is_none() && reg::exists(Root::User, &key).unwrap());
        // And without a change it goes.
        assert_eq!(run(&|| {}).entries, 1);
    }

    #[test]
    fn a_file_on_a_drive_that_is_away_is_not_gone() {
        let dir = Dir::new("away");
        assert!(is_there(&dir.0) && !is_there(&dir.0.join("none")));
        let free = ('D'..='Z').rev().map(|c| PathBuf::from(format!(r"{c}:\")));
        if let Some(root) = free.into_iter().find(|r| !r.exists()) {
            assert!(is_there(&root.join("Foo")), "{root:?}");
        }
    }

    #[test]
    fn without_a_backup_no_entry_is_removed() {
        let lab = Lab::new("no backup", Origin::User);
        let key = What::Key(lab.keys.hive.clone(), lab.keys.top.clone());
        let look = || World::test(&lab.dir.0, &lab.app);
        let job = Job {
            desk: &lab.desk,
            app: &lab.app,
            look: &look,
            again: &|| Ok(()),
            save: &|_| Err("The disk is full.".into()),
            bin: &|path, _| lab.move_to_bin(path),
        };
        let out = job.run(std::slice::from_ref(&key), &mut |_, _| true);
        assert_eq!(out.kept, [(key.clone(), "The disk is full.".into())]);
        assert!(reg::exists(Root::User, &lab.keys.top).unwrap() && out.backup.is_none());
        // One that cannot be saved whole.
        let target = lab.keys.kernel(&lab.keys.key("target"));
        lab.keys.link("link", &target).unwrap();
        let out = lab.run(&[key], &|_| {});
        assert_eq!((out.entries, out.kept.len()), (0, 1));
        assert!(reg::exists(Root::User, &lab.keys.top).unwrap());
    }

    #[test]
    fn nothing_more_goes_once_the_app_is_there_again() {
        let lab = Lab::new("again", Origin::User);
        let what =
            ["a", "b", "c"].map(|n| What::Folder(lab.dir.folder(&format!(r"Local\Foo\{n}"))));
        let asked = std::cell::Cell::new(0);
        let job = Job {
            desk: &lab.desk,
            app: &lab.app,
            look: &|| World::test(&lab.dir.0, &lab.app),
            // It is there at the second look only: that is enough.
            again: &|| {
                asked.set(asked.get() + 1);
                let there = asked.get() == 2;
                if there {
                    Err("Foo is installed again.".into())
                } else {
                    Ok(())
                }
            },
            save: &|text| save_in(&lab.at("bin"), text),
            bin: &|path, _| lab.move_to_bin(path),
        };
        let out = job.run(&what, &mut |_, _| true);
        assert_eq!(out.files, 1);
        let kept = |i: usize| (what[i].clone(), "Foo is installed again.".to_string());
        assert_eq!(out.kept, [kept(1), kept(2)]);
        assert!(lab.at(r"Local\Foo\c").exists() && !lab.at(r"Local\Foo\a").exists());
    }

    #[test]
    fn what_was_said_no_to_stays() {
        let lab = Lab::new("says no", Origin::User);
        let data = lab.dir.folder(r"Local\Foo");
        let what = [What::Folder(data.clone())];
        // Too large for the bin; the other process failed; it lies.
        for (code, why) in [
            (NO_BIN, NOT_TO_BIN),
            (FAILED, "Windows did not"),
            (RECYCLED, "Windows did not"),
        ] {
            let out = lab.run_with(&what, &|_| {}, &|_, _| code, &mut |_, _| true);
            assert!(
                out.files == 0 && out.kept[0].1.starts_with(why),
                "{:?}",
                out.kept
            );
        }
        // The user stops.
        let out = lab.run_with(&what, &|_| {}, &|_, _| panic!("it went on"), &mut |_, _| {
            false
        });
        assert_eq!(out.kept[0].1, STOPPED);
        // The PC changed since it was offered: another app is there now, or it cannot be read.
        for change in [
            (&|w: &mut World| w.others.push(data.clone())) as &dyn Fn(&mut World),
            &|w: &mut World| w.busy.push(data.join("x.exe")),
            &|w: &mut World| w.complete = false,
        ] {
            let out = lab.run_with(
                &what,
                change,
                &|_, _| panic!("it was moved"),
                &mut |_, _| true,
            );
            assert_eq!((out.files, out.kept.len()), (0, 1));
        }
        assert!(data.exists());
        // It is said if Windows did not keep to it.
        let out = lab.run_with(
            &what,
            &|_| {},
            &|p, _| {
                fs::remove_dir(p).unwrap();
                GONE_FOR_GOOD
            },
            &mut |_, _| true,
        );
        assert_eq!(out.kept[0].1, LOST);
    }

    /// Our own rights only for the entry of the machine, and never for a folder of the user.
    #[test]
    fn whose_rights_are_used() {
        for (origin, path, ours) in [
            (Origin::Machine, r"PF\Foo", true),
            (Origin::Machine, r"ProgramData\Foo", true),
            (Origin::Machine, r"Local\Foo", false),
            (Origin::User, r"ProgramData\Foo", false),
            (Origin::User, r"Local\Foo", false),
        ] {
            let lab = Lab::new("whose", origin);
            let folder = lab.dir.folder(path);
            let asked = std::cell::Cell::new(None);
            let bin = |path: &Path, with_ours| {
                asked.set(Some(with_ours));
                // With our rights everything above is held.
                let above = path.parent().unwrap();
                let held = fs::read_dir(above).unwrap().flatten();
                let held =
                    held.filter(|f| f.file_name().to_string_lossy().starts_with("~taskcontrol"));
                assert_eq!(held.count() == 1, with_ours);
                lab.move_to_bin(path)
            };
            let out = lab.run_with(&[What::Folder(folder)], &|_| {}, &bin, &mut |_, _| true);
            assert_eq!(
                (asked.get(), out.files),
                (Some(ours), 1),
                "{origin:?} {path}"
            );
        }
    }

    /// A program of the user swaps a folder between the tick and the removal.
    #[test]
    fn a_swapped_folder_leads_nowhere() {
        let lab = Lab::new("swapped", Origin::Machine);
        let find = lab.dir.folder(r"ProgramData\TaskControlTest\Foo");
        let victim = lab.dir.folder(r"victim\Foo");
        let above = find.parent().unwrap().to_path_buf();
        let never = |_: &Path, _| panic!("it was moved");
        // The folder above leads elsewhere.
        fs::remove_dir(&find).unwrap();
        make_junction(&above, victim.parent().unwrap()).unwrap();
        let what = [What::Folder(find.clone())];
        let out = lab.run_with(&what, &|_| {}, &never, &mut |_, _| true);
        assert_eq!((out.files, out.kept.len()), (0, 1));
        // The folder itself.
        fs::remove_dir(&above).unwrap();
        fs::create_dir_all(&find).unwrap();
        make_junction(&find, &victim).unwrap();
        let out = lab.run_with(&what, &|_| {}, &never, &mut |_, _| true);
        assert_eq!((out.files, out.kept.len()), (0, 1));
        assert!(victim.exists());
        // While it goes, nothing above can be changed any more.
        fs::remove_dir(&find).unwrap();
        fs::create_dir(&find).unwrap();
        let out = lab.run_with(
            &what,
            &|_| {},
            &|path, _| {
                assert!(fs::rename(&above, lab.at("elsewhere")).is_err());
                assert!(make_junction(&above, &victim).is_err());
                lab.move_to_bin(path)
            },
            &mut |_, _| true,
        );
        assert_eq!((out.files, out.kept.len()), (1, 0));
    }

    #[test]
    fn names_of_saved_entries() {
        for (name, is) in [
            ("1700000000 1.reg", true),
            ("1700000000 12.reg", true),
            ("1700000000.reg", false),
            (r"..\1700000000 1.reg", false),
            ("1700000000 1.reg.exe", false),
            ("1 a.reg", false),
            ("99999999999999999999999 1.reg", false),
            ("", false),
        ] {
            assert_eq!(is_backup(name), is, "{name}");
            let b = Backup {
                file: name.into(),
                app: String::new(),
                time: 0,
            };
            assert!(is || put_back(&b).is_err());
        }
        let dir = Dir::new("saved");
        let first = save_in(&dir.0, "a").unwrap();
        let second = save_in(&dir.0, "b").unwrap();
        assert!(first != second && is_backup(&first) && is_backup(&second));
        dir.file("other.txt");
        assert!(
            backups_in(&dir.0).is_empty(),
            "they do not say of which app"
        );
    }

    // ----- Only on GitHub -----

    /// A machine that nobody uses. What needs it returns at once on every other.
    pub(in super::super) fn on_github() -> bool {
        std::env::var_os("GITHUB_ACTIONS").is_some() && single::is_elevated()
    }

    /// Not a test of its own: `recycle` without `bin_has_room`.
    #[test]
    #[ignore = "started by other tests"]
    fn unchecked_child() {
        let path = std::env::args().skip_while(|a| a != "unchecked").nth(1);
        if let Some(path) = path.filter(|_| on_github()) {
            std::process::exit(move_to_bin(Path::new(&path)));
        }
    }

    fn to_bin_unchecked(path: &Path) -> i32 {
        let name = "uninstall::remove::tests::unchecked_child";
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--ignored", "--nocapture", "unchecked"])
            .arg(path)
            .output();
        done.unwrap().status.code().unwrap()
    }

    /// Takes something of this test out of the Recycle Bin again: to `to`.
    fn take_back(path: &Path, to: &Path) -> bool {
        let sid = crate::single::user_sid().unwrap();
        let drive = &path.to_str().unwrap()[..3];
        let Ok(bin) = fs::read_dir(format!(r"{drive}$Recycle.Bin\{sid}")) else {
            return false;
        };
        let mark: Vec<u8> = path
            .to_str()
            .unwrap()
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for file in bin.flatten() {
            let name = file.file_name().into_string().unwrap();
            let Some(rest) = name.strip_prefix("$I") else {
                continue;
            };
            // Version, size, time, length of the name, name and its end.
            let about = fs::read(file.path()).unwrap_or_default();
            if about.get(28..about.len().saturating_sub(2)) == Some(&mark[..]) {
                let there = file.path().with_file_name(format!("$R{rest}"));
                fs::rename(there, to).unwrap();
                fs::remove_file(file.path()).unwrap();
                return true;
            }
        }
        false
    }

    /// PF 2 and 4. Never on the PC of a user: the Recycle Bin is theirs, and Windows deletes for good
    /// what it has no room for.
    #[test]
    #[ignore = "uses the Recycle Bin"]
    fn admin_only_what_can_come_back_is_removed() {
        if !on_github() {
            return;
        }
        // Always in a process of its own: that one ends if Windows asks something.
        let desk = Desk::read().unwrap();
        let recycle = |path: &Path| to_bin(&desk, path, true);
        let dir = Dir::new("bin");
        let back = dir.0.join("back");
        // A folder with a junction in it: only the junction goes with it.
        let victim = dir.folder("victim");
        dir.file("victim/stays");
        let app = dir.folder("app");
        dir.file("app/a/b");
        make_junction(&dir.folder("app/link"), &victim).unwrap();
        assert_eq!(recycle(&app), RECYCLED);
        assert!(!app.exists());
        assert!(take_back(&app, &back));
        assert_eq!(fs::read_to_string(back.join("a/b")).unwrap(), "app/a/b");
        assert_eq!(fs::read_dir(&victim).unwrap().count(), 1);
        assert_ne!(
            fs::symlink_metadata(back.join("link"))
                .unwrap()
                .file_attributes()
                & 0x400,
            0
        );

        // A link itself.
        let link = dir.folder("link");
        make_junction(&link, &victim).unwrap();
        println!("a junction: {}", recycle(&link));
        assert_eq!(fs::read_dir(&victim).unwrap().count(), 1);
        println!("in the bin: {}", take_back(&link, &dir.0.join("link back")));

        // One file is in use: nothing at all is moved.
        let used = dir.folder("used");
        dir.file("used/a");
        dir.file("used/z");
        let file = dir.file("used/m/open");
        let open = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&file)
            .unwrap();
        println!("in use: {}", recycle(&used));
        assert!(!take_back(&used, &dir.0.join("used back")));
        assert!(used.join("a").exists() && used.join("z").exists() && file.exists());
        drop(open);

        // Too large for the bin. It has no content, so it needs no room.
        let big = dir.0.join("big");
        let f = File::create(&big).unwrap();
        // SAFETY: no buffers.
        unsafe {
            let h = HANDLE(f.as_raw_handle());
            DeviceIoControl(h, FSCTL_SET_SPARSE, None, 0, None, 0, Some(&mut 0), None).unwrap();
        }
        f.set_len(15 << 40).unwrap();
        drop(f);
        assert_eq!(recycle(&big), NO_BIN);
        assert!(big.exists());
        // Also without our own look at the room: Windows asks then, and the asking process ends.
        assert_eq!(to_bin_unchecked(&big), NO_BIN);
        assert!(big.exists());
        fs::remove_file(&big).unwrap();

        assert_ne!(recycle(&dir.0.join("not there")), RECYCLED);
    }

    /// The bin is switched off for the drive.
    #[test]
    #[ignore = "changes the settings of the Recycle Bin"]
    fn admin_without_a_bin_nothing_is_removed() {
        if !on_github() {
            return;
        }
        let desk = Desk::read().unwrap();
        let dir = Dir::new("bin off");
        let app = dir.folder("app");
        dir.file("app/a");
        let mut volume = [0u16; 64];
        let root = HSTRING::from(&dir.0.to_str().unwrap()[..3]);
        // SAFETY: the buffer outlives the call.
        unsafe { GetVolumeNameForVolumeMountPointW(&root, &mut volume) }.unwrap();
        let volume = String::from_utf16_lossy(&volume);
        let id = &volume[volume.find('{').unwrap()..=volume.find('}').unwrap()];
        const BIN: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
        let key = format!(r"{BIN}\{id}");
        reg::create(Root::User, &key, false).unwrap();
        let old = reg::number(Root::User, &key, "NukeOnDelete").unwrap();
        reg::set_number(Root::User, &key, "NukeOnDelete", 1).unwrap();
        let checked = to_bin(&desk, &app, true);
        let unchecked = to_bin_unchecked(&app);
        reg::set_number(Root::User, &key, "NukeOnDelete", old.unwrap_or(0)).unwrap();
        assert_eq!((checked, unchecked), (NO_BIN, NO_BIN));
        assert!(app.join("a").exists());
    }

    #[test]
    #[ignore = "makes a service and keys of the machine"]
    fn admin_a_service_and_keys_of_the_machine() {
        if !on_github() {
            return;
        }
        let lab = Lab::new("machine", Origin::Machine);
        let id = format!("TaskControlTest{}", std::process::id());
        let key = format!(r"SOFTWARE\TaskControlTest\{id}");
        reg::create(Root::Machine, &key, false).unwrap();
        reg::set_text(Root::Machine, &key, "v", "x").unwrap();
        let program = lab.at(r"PF\Foo\gone.exe");
        let sc = format!(r"{}\System32\sc.exe", crate::apps::windows_dir());
        let done = Command::new(sc)
            .args(["create", &id, "start=", "demand", "binPath="])
            .arg(&program)
            .status();
        assert!(done.unwrap().success());
        let ticked = [
            What::Key(Hive::Machine, key.clone()),
            What::Service(id.clone()),
        ];
        let out = lab.run(&ticked, &|_| {});
        assert_eq!((out.entries, out.kept.len()), (2, 0), "{:?}", out.kept);
        let service = keys::service_key(&id).unwrap();
        for key in [&key, &service] {
            assert!(!reg::exists(Root::Machine, key).unwrap(), "{key}");
        }
        put_back_from(&lab.at("bin").join(out.backup.unwrap())).unwrap();
        let path = reg::text(Root::Machine, &service, "ImagePath").unwrap();
        assert_eq!(path.as_deref(), program.to_str());
        assert!(reg::exists(Root::Machine, &key).unwrap());
        keys::delete(&Hive::Machine, &service).unwrap();
        keys::delete(&Hive::Machine, r"SOFTWARE\TaskControlTest").unwrap();
    }
}
