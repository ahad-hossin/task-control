//! Where the data lies, how it gets to another folder, and what is done when it cannot be used.
//!
//! The chosen folder is named in `STATE_KEY`, which only administrators change and which is known
//! before the history is opened. That one value decides which history is used, so a move has one
//! moment at which it happens. Before it, the old folder is complete and in use; after it, the new
//! one is. The folder that is not in use is noted beside it (`NEW`, `OLD`) before anything is
//! written there or left there, and is emptied at the next start that has opened a good history. One
//! with a history that is in no other folder is only noted (`KEPT`).

use std::ffi::{c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::mem::offset_of;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::{ffi, Connection, OpenFlags};
use windows::core::{Owned, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    BusType1394, BusTypeSd, BusTypeUsb, GetDriveTypeW, GetVolumeInformationByHandleW,
};
use windows::Win32::System::Ioctl::{StorageDeviceProperty, STORAGE_DEVICE_DESCRIPTOR};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use crate::apps::windows_dir;
use crate::control::{self, auto::Auto, Prio, Rule, RuleKind};
use crate::db::{self, Db, OpenOutcome};
use crate::dump;
use crate::lang;
use crate::recorder::{lock, Notice, Reply, Shared, WriterMsg};
use crate::reg::{self, Root};
use crate::sensors::temps::property;
use crate::setup::leftovers;
use crate::setup::{self, name, STATE_KEY};
use crate::single::{self, lower, same_path as same, wide, Folder, Why, DATA_DIR};
use crate::ui::actions::prio_name;
use crate::ui::fmt;
use crate::update;

/// The folder that is made in the one that the user chooses.
const FOLDER: &str = name!("Task Control", "");

// Values in `STATE_KEY`.
/// The chosen folder. Not there: `DATA_DIR`.
const DATA: &str = "Data"; // lang: no
/// Folders that a move writes or wrote to, and those that a move has left.
const NEW: &str = "DataNew";
const OLD: &str = "DataOld";
/// Folders with a history of their own that is not used. Only the uninstallation deletes them.
const KEPT: &str = "DataKept";
pub(crate) const VALUES: [&str; 4] = [DATA, NEW, OLD, KEPT];

/// Free space that is left beside the copy: above what stops the recording, see `db::disk_ok`.
const SPARE: u64 = 1200 << 20;
const COPY_STEP: usize = 1 << 20;
const PAGES_STEP: i32 = 128;

type Done<T = ()> = Result<T, String>;

// ----- What is noted -----

/// Where the values are. Tests have a key of their own.
#[derive(Clone)]
struct Book {
    root: Root,
    key: String,
    standard: PathBuf,
}

impl Book {
    fn real() -> Book {
        Book {
            root: Root::Machine,
            key: STATE_KEY.into(),
            standard: DATA_DIR.into(),
        }
    }

    /// What cannot be read is no folder, and is refused as one: a new history somewhere else must
    /// not begin without a word.
    fn chosen(&self) -> Option<PathBuf> {
        match reg::text(self.root, &self.key, DATA) {
            Ok(dir) => dir.map(PathBuf::from),
            Err(e) => Some(format!("? ({})", setup::plain(e)).into()),
        }
    }

    fn current(&self) -> PathBuf {
        self.chosen().unwrap_or_else(|| self.standard.clone())
    }

    fn list(&self, name: &str) -> Vec<PathBuf> {
        let all = reg::texts(self.root, &self.key, name).unwrap_or_default();
        let all = all.into_iter().filter(|p| !p.is_empty());
        all.map(PathBuf::from).collect()
    }

    fn set_list(&self, name: &str, all: &[PathBuf]) -> Done {
        if all.is_empty() {
            return reg::delete_value(self.root, &self.key, name).map_err(setup::plain);
        }
        let texts: Vec<_> = all.iter().map(|p| p.display().to_string()).collect();
        let units: Vec<u16> = texts.join("\0").encode_utf16().collect();
        reg::create(self.root, &self.key, false)
            .and_then(|_| reg::set_list(self.root, &self.key, name, &units))
            .map_err(setup::plain)
    }

    fn add(&self, name: &str, dir: &Path) -> Done {
        let mut all = self.list(name);
        if !all.iter().any(|p| same(p, dir)) {
            all.push(dir.into());
        }
        self.set_list(name, &all)?;
        self.flush()
    }

    fn remove(&self, name: &str, dir: &Path) -> Done {
        let mut all = self.list(name);
        all.retain(|p| !same(p, dir));
        self.set_list(name, &all)
    }

    /// What is in the folders that a move has left is in no history that is used from now on. So
    /// they stay, and `more` with them.
    fn keep(&self, more: Option<&Path>) -> Done {
        let mut all = self.list(KEPT);
        for dir in self.list(OLD).into_iter().chain(more.map(PathBuf::from)) {
            if !all.iter().any(|p| same(p, &dir)) {
                all.push(dir);
            }
        }
        // In this order: what ends in between leaves a folder in both.
        self.set_list(KEPT, &all)?;
        self.set_list(OLD, &[])
    }

    fn flush(&self) -> Done {
        reg::flush(self.root, &self.key).map_err(setup::plain)
    }

    /// From now on this folder is used. One write, so it is done or not.
    fn choose(&self, dir: &Path) -> Done {
        if same(dir, &self.standard) {
            reg::delete_value(self.root, &self.key, DATA)
        } else {
            let text = dir.display().to_string();
            reg::create(self.root, &self.key, false)
                .and_then(|_| reg::set_text(self.root, &self.key, DATA, &text))
        }
        .map_err(|e| {
            let e = setup::plain(e);
            format!("{} {e}", t!("The new place could not be stored."))
        })
    }

    /// From now on the history in `to` is used, which is another one. That in `from` stays there.
    fn leave(&self, from: &Path, to: &Path) -> Done {
        self.keep(Some(from))?;
        self.choose(to)?;
        let _ = self.remove(KEPT, to);
        let _ = self.flush();
        Ok(())
    }

    /// The moment of a move: `to` is complete. `moved` as for `tidy`, about `from`.
    fn switch(&self, from: &Path, to: &Path, moved: bool) -> Done {
        if !moved {
            self.keep(None)?;
        }
        self.add(OLD, from)?;
        self.choose(to)?;
        // If these fail, the next start does it: neither folder is emptied before.
        let _ = self.flush();
        let _ = self.remove(NEW, to);
        Ok(())
    }

    /// Empties the noted folders that are not in use. Call it only with a good history open in
    /// `here`; `moved` says that this history was copied there and checked. If it was not, as after
    /// damage, what a move has left may be the last good copy, for good. What could not be emptied
    /// stays noted and is returned.
    fn tidy(&self, here: &Path, moved: bool, empty: &dyn Fn(&Path) -> Done) -> Vec<String> {
        let mut failed = Vec::new();
        if !moved
            && self
                .remove(OLD, here)
                .and_then(|()| self.keep(None))
                .is_err()
        {
            return failed;
        }
        let _ = self.remove(KEPT, here);
        for name in [NEW, OLD] {
            let all = self.list(name);
            // Nothing goes before it is certain on the disk that `here` is the one in use.
            if all.is_empty() || self.flush().is_err() {
                continue;
            }
            let mut stay = all.clone();
            stay.retain(|dir| {
                if same(dir, here) {
                    return false;
                }
                if !drive_there(dir) {
                    return true;
                }
                match empty(dir) {
                    Ok(()) => false,
                    Err(e) => {
                        failed.push(e);
                        true
                    }
                }
            });
            if stay != all {
                let _ = self.set_list(name, &stay);
            }
        }
        failed
    }
}

pub(crate) fn drive_there(dir: &Path) -> bool {
    dir.ancestors().last().is_some_and(Path::exists)
}

fn inside(path: &Path, dir: &Path) -> bool {
    lower(path).starts_with(lower(dir))
}

/// The folder in use, or that should be, without looking whether it is there.
pub(crate) fn current() -> PathBuf {
    Book::real().current()
}

/// Every folder that can hold our data, for the uninstallation.
pub(crate) fn all() -> Vec<PathBuf> {
    let book = Book::real();
    let mut all = vec![book.standard.clone(), book.current()];
    all.extend(book.list(NEW));
    all.extend(book.list(OLD));
    all.extend(book.list(KEPT));
    let mut once: Vec<PathBuf> = Vec::new();
    for dir in all {
        if !once.iter().any(|d| same(d, &dir)) {
            once.push(dir);
        }
    }
    once
}

/// The folder of `--data`. It is not in `all`, whose folders an uninstallation empties.
static GIVEN: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn given() -> Option<PathBuf> {
    GIVEN.get().cloned()
}

/// A place is noted that a later installation has to know.
pub(crate) fn is_noted() -> bool {
    let values = reg::values(Root::Machine, STATE_KEY).unwrap_or_default();
    values.iter().any(|v| VALUES.contains(&v.as_str()))
}

/// For the uninstallation that deletes the data.
pub(crate) fn forget() -> Done {
    for name in VALUES {
        reg::delete_value(Root::Machine, STATE_KEY, name).map_err(setup::plain)?;
    }
    Ok(())
}

// ----- The start -----

/// Why the folder is not used.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Trouble {
    /// A chosen folder that cannot be reached.
    Missing,
    /// Others have rights to it: `repair` helps.
    Rights,
    /// The same, but it is not surely ours, and why: its rights are left alone.
    NotOurs(String),
    /// This folder is a link, and the data folder is it or below it.
    Link(PathBuf),
    /// Anything else that makes it unsafe.
    Unsafe,
}

/// Where the data should be.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Place {
    pub dir: PathBuf,
    /// From `--data`: it is not changed here.
    pub given: bool,
    /// `DATA_DIR`, which is made if it is not there.
    pub standard: bool,
    pub trouble: Option<Trouble>,
}

impl Place {
    pub(crate) fn find(given: Option<&Path>) -> Place {
        if let Some(dir) = given {
            let _ = GIVEN.set(dir.into());
        }
        let chosen = Book::real().chosen().filter(|_| given.is_none());
        Place {
            given: given.is_some(),
            standard: given.is_none() && chosen.is_none(),
            dir: given
                .map(PathBuf::from)
                .or(chosen)
                .unwrap_or_else(|| DATA_DIR.into()),
            trouble: None,
        }
    }

    /// Whether the folder may be created at the start. A chosen one was made by the move: if it is
    /// not there, the history is somewhere else.
    pub(crate) fn may_make(&self) -> bool {
        self.given || self.standard
    }

    pub(crate) fn refused(&mut self, why: Why) {
        self.trouble = Some(match why {
            Why::Open if !self.may_make() => Trouble::Missing,
            Why::Rule | Why::Inherits => match leftovers::not_ours(&self.dir, !self.standard) {
                Some(why) => Trouble::NotOurs(why),
                None => Trouble::Rights,
            },
            Why::Link => {
                Trouble::Link(single::link_in(&self.dir).unwrap_or_else(|| self.dir.clone()))
            }
            _ => Trouble::Unsafe,
        });
    }

    pub(crate) fn notice(&self) -> Option<Notice> {
        let dir = self.dir.clone();
        Some(match self.trouble.as_ref()? {
            Trouble::Missing => Notice::FolderMissing(dir),
            Trouble::Rights => Notice::FolderRights(dir),
            Trouble::NotOurs(_) | Trouble::Link(_) | Trouble::Unsafe => Notice::FolderRefused(dir),
        })
    }
}

/// Held by the one that changes the noted lists and what is in those folders.
static LISTS: Mutex<()> = Mutex::new(());

fn alone() -> Done<MutexGuard<'static, ()>> {
    match LISTS.try_lock() {
        Ok(one) => Ok(one),
        Err(TryLockError::Poisoned(e)) => Ok(e.into_inner()),
        Err(TryLockError::WouldBlock) => {
            Err(t!("Old data is still being deleted. Try again in a moment.").into())
        }
    }
}

/// This history was copied to `dir` and checked there.
fn was_moved(db: &Db, dir: &Path) -> rusqlite::Result<bool> {
    let mark = db.get_setting(db::MOVED_TO)?;
    Ok(mark.is_some_and(|m| same(Path::new(&m), dir)))
}

/// Once the recorder runs: empties the folders that a move left behind.
pub(crate) fn tidy(shared: &Arc<Shared>) {
    if shared.place.get().is_none_or(|p| p.given) {
        return;
    }
    let (Some(place), true) = (shared.place.get(), shared.data_dir.is_some()) else {
        return;
    };
    // As it is noted, which is not always the name that is worked with.
    let dir = place.dir.clone();
    let told = shared.clone();
    // Dropped without running when the history cannot be opened: then nothing is deleted.
    shared.write_db(Box::new(move |db| {
        let moved = was_moved(db, &dir)?;
        let run = move || {
            // If a move was faster, the next start does it.
            let Ok(_one) = alone() else { return };
            let left = Book::real().tidy(&dir, moved, &leftovers::delete_left);
            if !left.is_empty() {
                told.notify(Notice::Say {
                    title: t!("Old data is left").into(), // lang: max 63
                    text: left.join(" "),
                    warning: true,
                });
            }
        };
        // Files in use are waited for, and the rows shall not wait.
        let _ = std::thread::Builder::new().name("tidy".into()).spawn(run);
        Ok(Reply::Done)
    }));
}

// ----- To begin again in the same process -----

static AGAIN: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicBool = AtomicBool::new(false);
static NEWS: Mutex<Option<String>> = Mutex::new(None);

/// To begin again ends the control thread, and what is suspended would run.
pub(crate) fn nothing_suspended(shared: &Shared) -> Done {
    let held: Vec<u32> = {
        let rules = lock(&shared.rules);
        let held = rules.apps.iter().filter(|(_, s)| !s.frozen.is_empty());
        held.map(|(app, _)| *app).collect()
    };
    let Some(first) = held.first() else {
        return Ok(());
    };
    let apps = lock(&shared.apps);
    let name = apps.meta(*first).map_or(t!("An app"), |m| m.name.as_str());
    Err(tn!(
        n = held.len(),
        "{name} is suspended and would run again, because Task Control has to begin again for this. Resume it in Apps, then try again.",
        "{name} and {more} more are suspended and would run again, because Task Control has to begin again for this. Resume them in Apps, then try again.",
        name = name,
        more = held.len() - 1,
    ))
}

/// Ends the running copy in good order and starts it once more, without a new process: that would
/// need its own rights. `news` is said in Settings afterwards, which opens for that.
pub(crate) fn begin_again<'a>(shared: &Shared, news: impl Into<Option<&'a str>>) {
    // The user has ended it, or Windows or the uninstallation: then it ends.
    if shared.wait_stop(Duration::ZERO) {
        return;
    }
    *lock(&NEWS) = news.into().map(String::from);
    AGAIN.store(true, SeqCst);
    let hwnd = shared.ui_hwnd.load(SeqCst);
    if hwnd != 0 {
        // SAFETY: posting to a window that is gone fails and does nothing else.
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// Whether to start once more. True only once for each `begin_again`.
pub(crate) fn again() -> bool {
    AGAIN.swap(false, SeqCst)
}

/// The controller ends while the main window is open (true) or not.
pub(crate) fn note_window(open: bool) {
    WINDOW.store(open, SeqCst);
}

/// Whether the window was open before, and is to come back.
pub(crate) fn window_was_open() -> bool {
    WINDOW.swap(false, SeqCst)
}

/// There is something to say, so the window opens with Settings.
pub(crate) fn has_news() -> bool {
    lock(&NEWS).is_some()
}

/// It did not come out as was hoped: Settings opens, and what it shows is enough.
pub(crate) fn spoil_news() {
    if let Some(news) = &mut *lock(&NEWS) {
        news.clear();
    }
}

pub(crate) fn take_news() -> Option<String> {
    lock(&NEWS).take()
}

// ----- The move -----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    /// It cannot be cancelled any more.
    pub last: bool,
}

static NOW: Mutex<Option<Progress>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
const CANCELLED: &str = n!("Cancelled. The data is where it was.");

pub(crate) fn now() -> Option<Progress> {
    *lock(&NOW)
}

/// The same for the screen. In a test, only what the test itself `pretend`s.
pub(crate) fn shown() -> Option<Progress> {
    #[cfg(test)]
    return PRETEND.get();
    #[cfg(not(test))]
    now()
}

#[cfg(test)]
thread_local! {
    static PRETEND: std::cell::Cell<Option<Progress>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn pretend(progress: Option<Progress>) {
    PRETEND.set(progress);
}

pub(crate) fn cancel() {
    CANCEL.store(true, SeqCst);
}

/// For the end of the program: cancels, and waits a moment for the new folder to be empty again. If
/// it is not, the next start does it.
pub(crate) fn stop() {
    cancel();
    let begun = Instant::now();
    while now().is_some() && begun.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Holds the one place for a move until it is dropped.
struct Claim;

impl Claim {
    fn take(total: u64) -> Done<Claim> {
        let mut now = lock(&NOW);
        if now.is_some() {
            return Err(t!("The data is being moved already.").into());
        }
        CANCEL.store(false, SeqCst);
        *now = Some(Progress {
            done: 0,
            total,
            last: false,
        });
        Ok(Claim)
    }
}

/// So many bytes more are copied. An error when the user has cancelled.
fn step(bytes: u64) -> Done {
    if let Some(p) = &mut *lock(&NOW) {
        p.done = (p.done + bytes).min(p.total);
    }
    if CANCEL.load(SeqCst) {
        return Err(lang::get(CANCELLED).into());
    }
    Ok(())
}

/// The last moment to cancel.
fn last() -> Done {
    if let Some(p) = &mut *lock(&NOW) {
        p.last = true;
    }
    step(0)
}

impl Drop for Claim {
    fn drop(&mut self) {
        *lock(&NOW) = None;
    }
}

/// What the user is asked about.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Plan {
    pub from: PathBuf,
    pub to: PathBuf,
    pub bytes: u64,
    /// Memory dumps are among it.
    pub dumps: bool,
    /// A history is there already, as after `use_standard`: it is used, and nothing is copied.
    pub there: bool,
    /// The data in `from` cannot be used, so nothing is copied and a new history begins.
    pub begin: bool,
}

/// Whether the data in `from` can go into a folder in `chosen`, and how.
pub(crate) fn plan(chosen: &Path, from: &Path) -> Done<Plan> {
    look(chosen, from, true)
}

/// The same for another folder than one that cannot be used.
pub(crate) fn plan_without(chosen: &Path, from: &Path) -> Done<Plan> {
    look(chosen, from, false)
}

fn look(chosen: &Path, from: &Path, copy: bool) -> Done<Plan> {
    let (_held, chosen) = parent(chosen)?;
    if inside(&chosen, from) {
        return Err(t!("This folder belongs to Task Control. Choose another one.").into());
    }
    let to = chosen.join(FOLDER);
    if same(&to, from) {
        return Err(t!("The data is in this folder already.").into());
    }
    if to.to_str().is_none() {
        return Err(t!("The name of this folder cannot be used. Choose another one.").into());
    }
    if leftovers::waits(&to).unwrap_or(true) {
        return Err(
            t!("Windows still deletes old data in this folder at the next restart. Restart the PC first.")
                .into(),
        );
    }
    let unfinished = Book::real().list(NEW).iter().any(|p| same(p, &to));
    let there = there(&to, unfinished, &|dir| single::ours(dir).is_ok())?;
    let files = match copy {
        true => leftovers::data_files(from)?,
        false => Vec::new(),
    };
    let bytes = files.iter().map(|f| f.bytes).sum();
    if !there {
        room(bytes, db::free_bytes(&chosen))?;
    }
    Ok(Plan {
        from: from.into(),
        to,
        bytes,
        dumps: files.iter().any(|f| f.kind == leftovers::DUMPS),
        there,
        begin: !copy && !there,
    })
}

/// What `to` is: not there or empty (false), or a history to use (true).
fn there(to: &Path, unfinished: bool, ours: &dyn Fn(&Path) -> bool) -> Done<bool> {
    match fs::symlink_metadata(to) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        _ if ours(to) => {}
        _ => {
            return Err(tf!(
                "There is already a folder \"{name}\" here that other programs can change. Choose another place.",
                name = FOLDER
            ))
        }
    }
    if unfinished {
        return Ok(false);
    }
    if to.join("history.db").exists() {
        return Ok(true);
    }
    let mut entries = fs::read_dir(to).map_err(|e| e.to_string())?;
    if entries.any(|e| e.is_ok_and(|e| e.file_name() != "lock")) {
        return Err(tf!(
            "There is already a folder \"{name}\" with other files here. Choose another place.",
            name = FOLDER
        ));
    }
    Ok(false)
}

fn room(bytes: u64, free: Option<u64>) -> Done {
    let free = free.ok_or(t!(
        "Windows does not say how much space is free on this drive."
    ))?;
    let need = bytes.saturating_add(SPARE);
    if free < need {
        return Err(tf!(
            "There is not enough space on this drive: {need} are needed and {free} are free.",
            need = fmt::bytes(need),
            free = fmt::bytes(free)
        ));
    }
    Ok(())
}

/// Opens the folder that the user chose, if the data may go there, and returns where it really is.
/// While the handle is open, nobody can put another folder in its place.
fn parent(chosen: &Path) -> Done<(Owned<HANDLE>, PathBuf)> {
    const NETWORK: &str =
        n!("This is a folder in the network. Choose a folder on a drive of this PC.");
    const CLOUD: &str =
        n!("This folder is synchronised with a cloud. Choose one that stays on this PC only.");
    const TAKEN_OUT: &str =
        n!("This drive can be taken out, and the history with it. Choose a drive that stays in the PC.");
    if chosen.as_os_str().to_string_lossy().starts_with(r"\\") {
        return Err(lang::get(NETWORK).into());
    }
    if !single::local_path(chosen) {
        return Err(t!("Choose a folder on a drive of this PC.").into());
    }
    let root = chosen.ancestors().last().map(wide).unwrap_or_default();
    // SAFETY: the name ends with NUL.
    match unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } {
        DRIVE_FIXED => {}
        DRIVE_REMOTE => return Err(lang::get(NETWORK).into()),
        _ => return Err(lang::get(TAKEN_OUT).into()),
    }
    // Before the links: a synchronised folder is one too.
    if in_cloud(chosen) {
        return Err(lang::get(CLOUD).into());
    }
    let held = single::hold(chosen).map_err(|why| match why {
        Why::Link => tf!(
            "{folder} is a link to another place. Choose the other place itself.",
            folder = single::link_in(chosen)
                .as_deref()
                .unwrap_or(chosen)
                .display()
        ),
        Why::Path => lang::get(NETWORK).into(),
        _ => t!("This folder could not be opened. Choose another one.").into(),
    })?;
    // In full, not in a short name or below a letter of `subst`, which can be gone tomorrow.
    let chosen = &single::real_path(*held).ok_or(t!("This folder could not be opened."))?;
    if in_cloud(chosen) {
        return Err(lang::get(CLOUD).into());
    }
    if can_be_taken_out(chosen) {
        return Err(lang::get(TAKEN_OUT).into());
    }
    let system = file_system(*held).unwrap_or_default();
    if !["NTFS", "ReFS"].contains(&system.as_str()) {
        return Err(
            t!("Task Control cannot protect files on this drive. Choose one that is formatted with NTFS or ReFS.")
                .into(),
        );
    }
    if inside(chosen, Path::new(windows_dir())) {
        return Err(t!("This folder belongs to Windows. Choose another one.").into());
    }
    Ok((held, chosen.into()))
}

fn file_system(h: HANDLE) -> Option<String> {
    let mut name = [0u16; 32];
    // SAFETY: the handle is open.
    unsafe { GetVolumeInformationByHandleW(h, None, None, None, None, Some(&mut name)) }.ok()?;
    let len = name.iter().position(|&u| u == 0)?;
    Some(String::from_utf16_lossy(&name[..len]))
}

/// USB drives with a fixed disk in them count as fixed for `GetDriveTypeW`. False if the drive does
/// not say.
fn can_be_taken_out(path: &Path) -> bool {
    let root = path.to_string_lossy();
    let volume = format!(r"\\.\{}", &root[..2]);
    // Access 0: asks, and neither reads nor wakes the drive.
    let about = OpenOptions::new().access_mode(0).open(volume).ok();
    let about = about.and_then(|file| property(&file, StorageDeviceProperty));
    let at = offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
    let bus = about.and_then(|a| Some(i32::from_le_bytes(a.get(at..at + 4)?.try_into().ok()?)));
    bus.is_some_and(|bus| [BusTypeUsb.0, BusType1394.0, BusTypeSd.0].contains(&bus))
}

/// Inside a folder of OneDrive or any other program that has told Windows that it synchronises.
///
/// shortcut: one that does not tell Windows is not known; name such programs here if that is seen.
fn in_cloud(path: &Path) -> bool {
    const ROOTS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let programs = reg::subkeys(Root::Machine, ROOTS).unwrap_or_default();
    programs.iter().any(|program| {
        let key = format!(r"{ROOTS}\{program}\UserSyncRoots");
        let users = reg::values(Root::Machine, &key).unwrap_or_default();
        users.iter().any(|user| {
            let root = reg::text(Root::Machine, &key, user).ok().flatten();
            root.is_some_and(|root| !root.is_empty() && inside(path, Path::new(&root)))
        })
    })
}

/// Where a move can fail or be cut off. Tests do both at each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum At {
    Noted,
    Made,
    File,
    Pages,
    Copied,
    Checked,
    Switched,
}

/// What `carry` needs of the rest.
#[derive(Clone)]
struct Way {
    book: Book,
    /// Makes the new folder and keeps it from being replaced as long as it holds the result.
    make: fn(&Path) -> Done<Held>,
    empty: fn(&Path) -> Done,
    at: Arc<dyn Fn(At) -> Done + Send + Sync>,
}

/// Its `firm_path` and handles.
type Held = Option<(PathBuf, Owned<HANDLE>, Owned<HANDLE>)>;

/// Does what the user agreed to. It may take minutes. If all goes well the program begins again and
/// uses the new folder; an error means that everything is as before.
pub(crate) fn go(shared: &Arc<Shared>, agreed: &Plan) -> Done {
    transfer(shared, agreed)?;
    let news = match agreed.there {
        true => t!("This history is used now, and recording goes on."),
        false if agreed.begin => t!("A new history begins here, and recording goes on."),
        false => t!("The history has moved, and recording goes on."),
    };
    begin_again(shared, news);
    Ok(())
}

/// The same without beginning again: the caller sees to that, or to the end of this copy. The next
/// copy to start uses the new folder.
pub(crate) fn transfer(shared: &Arc<Shared>, agreed: &Plan) -> Done {
    nothing_suspended(shared)?;
    let _one = alone()?;
    let _claim = Claim::take(agreed.bytes)?;
    // The other way round `dump` looks here, so only one of the two goes on.
    if dump::now().is_some() {
        return Err(t!("A memory dump is being saved. Try again when it is finished.").into());
    }
    // `update` looks here in the same way.
    if update::installing(shared) {
        return Err(lang::get(update::INSTALLING).into());
    }
    let chosen = agreed.to.parent().ok_or(t!("There is no such folder."))?;
    // Held to the end, and all of it looked at again: the question may have been open for long.
    let (_parent, _) = parent(chosen)?;
    let now = look(chosen, &agreed.from, !agreed.begin)?;
    if now.there != agreed.there {
        return Err(t!("The folder has changed. Choose it again.").into());
    }
    let book = Book::real();
    if agreed.there {
        book.leave(&agreed.from, &agreed.to)?;
    } else {
        let way = Way {
            book,
            make: |dir| match single::claim(dir, true) {
                Folder::Held(dir, folder, lock) => Ok(Some((dir, folder, lock))),
                Folder::Busy => Err(t!("Another program is using the new folder.").into()),
                Folder::Refused(why) => Err(tf!(
                    "The new folder could not be made ({why}).",
                    why = format!("{why:?}")
                )),
            },
            empty: leftovers::delete_left,
            at: Arc::new(|_| Ok(())),
        };
        match agreed.begin {
            true => begin(&way, &now)?,
            false => carry(&way, shared, &now)?,
        }
    }
    Ok(())
}

/// A new, empty folder instead of one that cannot be used. The next start makes the history in it.
fn begin(way: &Way, plan: &Plan) -> Done {
    // What a move has left there is no whole history.
    if way.book.list(NEW).iter().any(|p| same(p, &plan.to)) {
        (way.empty)(&plan.to)?;
        way.book.remove(NEW, &plan.to)?;
    }
    let _held = (way.make)(&plan.to)?;
    way.book.leave(&plan.from, &plan.to)
}

/// The two folders of a `Plan` by their `firm_path`.
struct Dirs {
    from: PathBuf,
    to: PathBuf,
}

fn carry(way: &Way, shared: &Shared, plan: &Plan) -> Done {
    let Plan { from, to, .. } = plan;
    // What an earlier try has left.
    if way.book.list(NEW).iter().any(|p| same(p, to)) {
        (way.empty)(to)?;
    }
    way.book.add(NEW, to)?;
    let done = (way.at)(At::Noted).and_then(|()| {
        let held = (way.make)(to)?;
        (way.at)(At::Made)?;
        // What is in use goes by the name that is held.
        let dirs = Dirs {
            from: shared.data_dir.clone().unwrap_or_else(|| from.clone()),
            to: held.as_ref().map_or_else(|| to.clone(), |h| h.0.clone()),
        };
        copy_files(way, &dirs.from, &dirs.to)?;
        copy_history(way, shared, plan, dirs)
    });
    if done.is_err() && !same(&way.book.current(), to) && (way.empty)(to).is_ok() {
        let _ = way.book.remove(NEW, to);
    }
    done
}

/// Everything in `from` but the history itself, each file with its name in `from`.
fn other_files(from: &Path) -> Done<Vec<(PathBuf, PathBuf)>> {
    let mut all = Vec::new();
    for file in leftovers::data_files(from)? {
        let name = file.path.strip_prefix(from).map_err(|e| e.to_string())?;
        let main = name.to_string_lossy();
        if file.kind == leftovers::TEMPORARY || main == "lock" || main.starts_with("history.db") {
            continue;
        }
        all.push((name.to_path_buf(), file.path));
    }
    Ok(all)
}

/// While the recording goes on.
fn copy_files(way: &Way, from: &Path, to: &Path) -> Done {
    for (name, path) in other_files(from)? {
        let failed = |e| {
            format!(
                "{} {e}",
                tf!("{file} could not be copied.", file = path.display())
            )
        };
        let target = to.join(name);
        fs::create_dir_all(target.parent().unwrap_or(to)).map_err(failed)?;
        let mut source = File::open(&path).map_err(failed)?;
        let mut copy = OpenOptions::new();
        let mut copy = copy
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(failed)?;
        let mut buf = vec![0; COPY_STEP];
        loop {
            let n = source.read(&mut buf).map_err(failed)?;
            if n == 0 {
                break;
            }
            copy.write_all(&buf[..n]).map_err(failed)?;
            step(n as u64)?;
        }
        // The age of a copy from before an upgrade is told by it.
        let times = source.metadata().and_then(|m| m.modified());
        times.and_then(|t| copy.set_modified(t)).map_err(failed)?;
        copy.sync_all().map_err(failed)?;
        (way.at)(At::File)?;
    }
    Ok(())
}

/// The history and the switch, on the thread that writes it: until that is through nothing else is
/// written, and what comes meanwhile goes into the new file.
fn copy_history(way: &Way, shared: &Shared, plan: &Plan, dirs: Dirs) -> Done {
    let failed = t!("The history is not open, so it cannot be moved.");
    let writer = shared.writer.get().ok_or(failed)?;
    writer.send(WriterMsg::Flush).map_err(|_| failed)?;
    let (say, said) = channel();
    let (way, plan) = (way.clone(), plan.clone());
    shared.write_db(Box::new(move |db| {
        let _ = say.send(move_history(&way, db, &plan, &dirs));
        Ok(Reply::Done)
    }));
    // Without an answer the history is off, and the job was dropped.
    said.recv().map_err(|_| failed)?
}

fn move_history(way: &Way, db: &mut Db, plan: &Plan, dirs: &Dirs) -> Done {
    let Plan { from, to, .. } = plan;
    let file = dirs.to.join("history.db");
    let moved =
        was_moved(db, from).map_err(|e| format!("{} {e}", t!("The history could not be read.")))?;
    copy_pages(way, db.conn(), &file)?;
    (way.at)(At::Copied)?;
    check(&file)?;
    let mut new = match db::open(&dirs.to) {
        Ok((Some(new), OpenOutcome::Opened)) => new,
        Ok(_) => return Err(unusable(String::new())),
        Err(e) => return Err(unusable(e.to_string())),
    };
    let mark = to
        .to_str()
        .ok_or(t!("The name of the folder is not usable."))?;
    new.conn()
        .execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
            [db::MOVED_TO, mark],
        )
        .and_then(|_| {
            new.conn()
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        })
        .map_err(|e| unusable(e.to_string()))?;
    let written = OpenOptions::new().write(true).open(&file);
    written
        .and_then(|f| f.sync_all())
        .map_err(|e| unusable(e.to_string()))?;
    // The writer sets a damaged history aside under another name. From here on it cannot.
    let mut added = other_files(&dirs.from)?.into_iter();
    if let Some((name, _)) = added.find(|f| !dirs.to.join(&f.0).exists()) {
        return Err(tf!(
            "{file} was added while the data was copied, so nothing was moved. Try again.",
            file = name.display()
        ));
    }
    last()?;
    (way.at)(At::Checked)?;
    way.book.switch(from, to, moved)?;
    let _ = (way.at)(At::Switched);
    std::mem::replace(db, new).close_clean();
    Ok(())
}

fn unusable(why: String) -> String {
    format!("{} {why}", t!("The copy of the history is not usable."))
}

/// Reads the whole copy, and marks it as checked. `db::open` would do it too, but could not be
/// cancelled, and rows and the end of the program wait for this thread.
fn check(file: &Path) -> Done {
    unsafe extern "C" fn cancelled(_: *mut c_void) -> c_int {
        CANCEL.load(SeqCst).into()
    }
    let failed = |e: rusqlite::Error| match CANCEL.load(SeqCst) {
        true => lang::get(CANCELLED).into(),
        false => unusable(e.to_string()),
    };
    let conn = Connection::open(file).map_err(failed)?;
    // SAFETY: the function needs nothing but a static.
    unsafe { ffi::sqlite3_progress_handler(conn.handle(), 1000, Some(cancelled), null_mut()) };
    let said: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(failed)?;
    step(0)?;
    if said != "ok" {
        return Err(unusable(said));
    }
    let mark = "UPDATE meta SET value=1 WHERE key='clean'";
    conn.execute(mark, []).map(drop).map_err(failed)
}

/// SQLite's own copy of an open database, with what is still in its log.
fn copy_pages(way: &Way, from: &Connection, to: &Path) -> Done {
    /// So many steps, 32 MB, are left to write to the disk at the end, where nothing can cancel.
    const STEPS_KEPT: u32 = 64;

    let failed =
        |why: &dyn std::fmt::Display| format!("{} {why}", t!("The history could not be copied."));
    let dest = Connection::open(to).map_err(|e| failed(&e))?;
    let file = OpenOptions::new().write(true).open(to);
    let file = file.map_err(|e| failed(&e))?;
    let mut steps = 0;
    // SAFETY: both connections outlive the copy, which is finished exactly once.
    unsafe {
        let main = c"main".as_ptr();
        let copy = ffi::sqlite3_backup_init(dest.handle(), main, from.handle(), main);
        if copy.is_null() {
            return Err(failed(&t!("It did not start.")));
        }
        let page: i64 = from
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap_or(0);
        let give_up = Instant::now() + Duration::from_secs(20);
        let mut left = None;
        let stopped = loop {
            let code = ffi::sqlite3_backup_step(copy, PAGES_STEP);
            let now = ffi::sqlite3_backup_remaining(copy);
            let pages = left.replace(now).map_or(PAGES_STEP, |was: i32| was - now);
            let go_on = step(pages.max(0) as u64 * page as u64);
            match code {
                ffi::SQLITE_DONE => break go_on.err(),
                ffi::SQLITE_OK => {
                    steps += 1;
                    if steps % STEPS_KEPT == 0 {
                        let _ = file.sync_data(); // a failure comes again at the end
                    }
                }
                ffi::SQLITE_BUSY | ffi::SQLITE_LOCKED if Instant::now() < give_up => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                code => break Some(failed(&ffi::Error::new(code))),
            }
            if let Err(why) = go_on.and_then(|()| (way.at)(At::Pages)) {
                break Some(why);
            }
        };
        let end = ffi::sqlite3_backup_finish(copy);
        match stopped {
            Some(why) => Err(why),
            None if end != ffi::SQLITE_OK => Err(failed(&ffi::Error::new(end))),
            None => Ok(()),
        }
    }
}

// ----- When it cannot be used -----

/// "Try again": begins again if the folder is there now.
pub(crate) fn try_again(shared: &Shared, place: &Place) -> Done {
    nothing_suspended(shared)?;
    if place.trouble == Some(Trouble::Missing) {
        single::hold(&place.dir).map_err(|_| t!("It is still not there.").to_string())?;
    }
    begin_again(shared, t!("Recording goes on."));
    Ok(())
}

/// Begins again with the standard folder. The chosen one is left as it is, wherever it is.
pub(crate) fn use_standard(shared: &Shared, place: &Place) -> Done {
    nothing_suspended(shared)?;
    let _one = alone()?;
    let book = Book::real();
    if leftovers::waits(&book.standard).unwrap_or(true) {
        return Err(
            t!("Restart the PC first: Windows still deletes old data in that folder.").into(),
        );
    }
    book.leave(&place.dir, &book.standard)?;
    begin_again(
        shared,
        t!("The standard folder is used now, and recording goes on."),
    );
    Ok(())
}

/// The rules that `take_rules` takes, in words, for the question before `repair`. They are read from
/// a file that others can still change.
pub(crate) fn rules_to_go(place: &Place) -> Vec<String> {
    let file = place.dir.join("history.db");
    let read = || -> rusqlite::Result<Vec<Rule>> {
        let conn = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        control::rules_of_ours_alone(&conn)
    };
    let words = |r: Rule| {
        let app = r.path.rsplit('\\').next().unwrap_or_default().to_string();
        match Prio::from_stored(r.value).filter(|_| r.kind == RuleKind::Priority) {
            Some(prio) => tf!(
                "{app}: priority {level}",
                app = app,
                level = prio_name(prio)
            ),
            None => match r.kind {
                RuleKind::Efficiency => tf!("{app}: efficiency mode", app = app),
                RuleKind::Auto => match Auto::unpack(r.value) {
                    Some(rule) => format!("{app}: {}", rule.text()),
                    None => tf!("{app}: automatic rule", app = app),
                },
                _ => tf!("{app}: processor cores", app = app),
            },
        }
    };
    read().unwrap_or_default().into_iter().map(words).collect()
}

/// Windows has the other rules too, and one that it does not have is not carried out. Priority and
/// cores are in the history alone: any program could have written them there, to be carried out with
/// our rights.
fn take_rules(dir: &Path) -> rusqlite::Result<()> {
    let file = dir.join("history.db");
    if matches!(file.try_exists(), Ok(false)) {
        return Ok(());
    }
    let conn = Connection::open(file)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    // We make neither. A trigger could put back what is deleted here.
    let sql = "SELECT type,name FROM sqlite_master WHERE type IN ('trigger','view')";
    let foreign: Vec<(String, String)> = conn
        .prepare(sql)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (kind, name) in foreign {
        conn.execute_batch(&format!("DROP {kind} \"{}\"", name.replace('"', "\"\"")))?;
    }
    for rule in control::rules_of_ours_alone(&conn)? {
        conn.execute("DELETE FROM rule WHERE id=?1", [rule.id])?;
    }
    if !control::rules_of_ours_alone(&conn)?.is_empty() {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    // What an automatic rule has changed: it too would be carried out with our rights. A file from
    // before version 6 has no such table.
    let held = "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='held'";
    if conn.query_row(held, [], |r| r.get::<_, i64>(0))? > 0 {
        conn.execute("DELETE FROM held", [])?;
    }
    // The whole file is checked at the next start, whatever it says of itself.
    conn.execute("UPDATE meta SET value=0 WHERE key='clean'", [])?;
    Ok(())
}

/// Sets the rights of the folder again, takes the rules and begins again.
pub(crate) fn repair(shared: &Shared, place: &Place) -> Done {
    nothing_suspended(shared)?;
    // Again after nobody else can add anything.
    let ours = || match leftovers::not_ours(&place.dir, !place.standard) {
        Some(why) => Err(tf!(
            "This folder is not repaired: {why}. Choose another one.",
            why = why
        )),
        None => Ok(()),
    };
    ours()?;
    single::repair(&place.dir, &|| {
        ours()?;
        take_rules(&place.dir).map_err(|e| {
            format!(
                "{} {e}",
                t!("The rules in the history could not be removed, so it is not used.")
            )
        })
    })?;
    begin_again(
        shared,
        t!("Repaired. Only administrators can open the folder, and recording goes on."),
    );
    Ok(())
}

#[cfg(test)]
mod tests;
