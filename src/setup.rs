//! Install, update and uninstall. Every name is a constant and no path comes from the environment,
//! which any normal program of the user can change.
//!
//! The program runs as administrator from now on, so its folder and its task may be changed by
//! administrators only, and every step of the installation can be undone.

pub(crate) mod leftovers;
pub mod task;
pub mod taskmgr;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{s, w, Interface, Owned, BOOL, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE, HWND, LPARAM,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Security::Authorization::SE_FILE_OBJECT;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, FILE_SHARE_NONE, FILE_SHARE_READ, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::ProcessStatus::{EnumProcesses, GetMappedFileNameW};
use windows::Win32::System::RemoteDesktop::{
    WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName, WTS_CURRENT_SESSION,
    WTS_INFO_CLASS,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, INFINITE, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Controls::{
    TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CANCEL_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
    TDF_SIZE_TO_CONTENT, TDF_USE_COMMAND_LINKS,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetWindowThreadProcessId, MessageBoxW, PostMessageW, IDYES,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNO, WM_CLOSE,
};

use crate::block;
use crate::db;
use crate::etw;
use crate::lang::{self, Lang};
use crate::place;
use crate::recorder::Shared;
use crate::reg::{self, Root};
use crate::sensors::driver::{self, Removal};
use crate::single::{self, wide, Folder, Sd, Why, SHOW_EVENT};
use crate::ui::fmt;
use taskmgr::Redirect;

/// A name that Windows knows us by. Tests get their own, so none can touch the real program.
macro_rules! name {
    ($name:literal, $rest:literal) => {
        if cfg!(test) {
            concat!($name, " Test", $rest) // lang: no
        } else {
            concat!($name, $rest)
        }
    };
}
pub(crate) use name;

pub const DIR: &str = name!(r"C:\Program Files\Task Control", "");
pub const EXE: &str = name!(r"C:\Program Files\Task Control", r"\taskcontrol.exe");
/// Key under `HKEY_LOCAL_MACHINE` for what must survive a lost history file. Made by whoever first
/// needs it, with `reg::create`.
pub const STATE_KEY: &str = name!(r"SOFTWARE\Task Control", "");
/// Window class of the controller window, by which running copies are found.
pub(crate) const CLASS: &str = name!("TaskControl.Controller", "");
const NEW: &str = name!(r"C:\Program Files\Task Control", r"\taskcontrol.new.exe");
const OLD: &str = name!(r"C:\Program Files\Task Control", r"\taskcontrol.old.exe");
/// A new version that was downloaded. It installs itself: see `update::load`.
pub(crate) const UPDATE: &str = name!(r"C:\Program Files\Task Control", r"\taskcontrol.update.exe");
const RESTORE: &str = name!(
    r"C:\Program Files\Task Control",
    r"\restore-task-manager.reg"
);
const LINK: &str = name!("Task Control", ".lnk");
pub(crate) const ENTRY: &str = name!(
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Task Control",
    ""
);
const MUTEX: &str = name!(r"Global\TaskControl.Setup", "");

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Administrators and SYSTEM change the folder, users may read and start what is in it.
const DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)";
/// Takes away the value that sends Task Manager to us, and nothing else.
// lang: no
const RESTORE_TEXT: &str = "Windows Registry Editor Version 5.00\r\n\r\n\
    [HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options\\taskmgr.exe]\r\n\
    \"Debugger\"=-\r\n";

type Done<T = ()> = Result<T, String>;

/// This process runs from the installed file.
pub fn installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| is_exe(&exe))
}

fn is_exe(path: &Path) -> bool {
    path.as_os_str().eq_ignore_ascii_case(EXE)
}

/// Installs or updates. 0: done, 1: failed and undone, 2: refused, nothing changed.
pub fn install(quiet: bool) -> i32 {
    if !single::is_elevated() {
        return with_rights();
    }
    match put_in_with(|_| Ok(()), !quiet || shows_window()) {
        Ok(()) => {
            tell(
                quiet,
                true,
                t!("Task Control is installed. It starts when you sign in."),
            );
            0
        }
        Err((code, text)) => {
            let text = |first: &str| format!("{first}\n\n{text}");
            // `install_from` looks for the first sentence, so there it is always English.
            let heard = quiet && tell(quiet, false, &text(NOT_INSTALLED));
            // Who asked for this can have been closed for it, and then nobody would say it.
            if !heard {
                tell(false, false, &text(t!("Task Control was not installed.")));
            }
            code
        }
    }
}

/// How the installer begins to say why. Not translated: see `install_from`.
const NOT_INSTALLED: &str = "Task Control was not installed."; // lang: no
const NOT_STARTED: &str = n!("The installation did not start.");

/// Installs from the running copy: see `install_from`.
pub(crate) fn install_here() -> Done {
    let exe = std::env::current_exe().map_err(|e| format!("{} {e}", lang::get(NOT_STARTED)))?;
    install_from(&exe)
}

/// Has this file install itself and waits for it. If all goes well, that ends the running copy. The
/// error is what the installer says.
pub(crate) fn install_from(exe: &Path) -> Done {
    let started = Command::new(exe)
        .args(["--install", "--quiet"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    let out = started.map_err(|e| format!("{} {e}", lang::get(NOT_STARTED)))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let why = said.find(NOT_INSTALLED);
    let why = why.map_or("", |at| said[at + NOT_INSTALLED.len()..].trim());
    let said = format!("{} {why}", t!("Task Control was not installed."));
    Err(said.trim_end().replace("\n\n", " "))
}

/// Removes the program and all it changed in Windows, and its data if the user says so, or with
/// `everything`, which goes with `quiet`. 0: done, 1: something is left and was named, 2: refused or
/// cancelled, nothing changed. What was undone before a failure stays undone, and every step can be
/// run again.
pub fn uninstall(quiet: bool, everything: bool) -> i32 {
    if quiet && lang::now() != Lang::English {
        return lang::english(|| uninstall(quiet, everything)); // for scripts
    }
    if !single::is_elevated() {
        return with_rights();
    }
    let refused = |text: &str| {
        tell(
            quiet,
            false,
            &format!("{}\n\n{text}", t!("Task Control was not removed.")),
        );
        2
    };
    let everything = if quiet {
        everything
    } else {
        match ask(&leftovers::data_found()) {
            Ok(Some(everything)) => everything,
            Ok(None) => return 2,
            Err(e) => {
                const COMMAND: &str = "taskcontrol --uninstall --quiet"; // lang: no
                return refused(&format!(
                    "{} {e} {}\n{COMMAND}",
                    t!("Windows could not show the question."),
                    t!("This asks nothing and keeps your history:")
                ));
            }
        }
    };
    let (_one, out) = match take_out(everything, &|_| Ok(())) {
        Ok(done) => done,
        Err(text) => return refused(&text),
    };
    let good = out.failed.is_empty();
    tell(quiet, good, &report(&out, everything));
    // Last, because it tries for a short time only. It keeps `_one` open until it is done.
    if out.removed && installed() {
        if let Err(e) = delete_after_us(DIR, EXE) {
            tell(
                quiet,
                false,
                &format!(
                    "{} {e}",
                    tf!("Delete the folder {folder} yourself.", folder = DIR)
                ),
            );
            return 1;
        }
    }
    i32::from(!good)
}

const KEEP: i32 = 101;
const EVERYTHING: i32 = 102;

/// Whether to remove everything. `None`: the user wants to keep the program.
fn ask(found: &[(&'static str, u64)]) -> Done<Option<bool>> {
    let list = found
        .iter()
        .map(|(what, bytes)| format!("\n{}: {}", lang::get(what), fmt::bytes(*bytes)))
        .collect::<String>();
    let text = if found.is_empty() {
        t!("Task Control has stored no data on this PC.").into()
    } else {
        format!("{}\n{list}", t!("Task Control has stored on this PC:"))
    };
    let title = wide(t!("Uninstall Task Control?"));
    // The first line is the button, the second what it does.
    let button = |title: &str, text: &str| wide(format!("{title}\n{text}"));
    let (text, keep, all) = (
        wide(text),
        button(t!("Uninstall"), t!("Keeps your history and settings.")),
        button(
            t!("Uninstall and remove everything"),
            t!("Deletes the data above too. It cannot be brought back."),
        ),
    );
    let buttons = [(KEEP, &keep), (EVERYTHING, &all)].map(|(id, text)| TASKDIALOG_BUTTON {
        nButtonID: id,
        pszButtonText: PCWSTR(text.as_ptr()),
    });
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_USE_COMMAND_LINKS | TDF_SIZE_TO_CONTENT,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Task Control"),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: KEEP,
        ..Default::default()
    };
    type Show = unsafe extern "system" fn(
        *const TASKDIALOGCONFIG,
        *mut i32,
        *mut i32,
        *mut BOOL,
    ) -> HRESULT;
    let mut chosen = 0;
    // Loaded only here: nothing else needs this library. The manifest inside the program, see
    // `.cargo/config.toml`, makes it the version that has this function.
    // SAFETY: the function has this type. What `config` points to outlives the call.
    unsafe {
        let library = LoadLibraryExW(w!("comctl32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
        let show = GetProcAddress(library.map_err(plain)?, s!("TaskDialogIndirect"))
            .ok_or(t!("A part of it is missing."))?;
        let show = std::mem::transmute::<unsafe extern "system" fn() -> isize, Show>(show);
        show(&config, &mut chosen, null_mut(), null_mut())
            .ok()
            .map_err(plain)?;
    }
    Ok(match chosen {
        KEEP => Some(false),
        EVERYTHING => Some(true),
        _ => None,
    })
}

/// What the user reads at the end.
fn report(out: &Outcome, everything: bool) -> String {
    let mut text = String::from(match (out.removed, out.failed.is_empty()) {
        (true, true) => t!("Task Control was removed."),
        (true, false) => t!("Task Control was removed, but this is left:"),
        (false, _) => t!("Task Control was not removed. This failed:"),
    });
    for what in &out.failed {
        text += &format!("\n- {what}");
    }
    for note in &out.notes {
        text += &format!("\n\n{note}");
    }
    if !out.waiting.is_empty() {
        text += &format!(
            "\n\n{}\n{}",
            t!("This is in use and goes when the PC restarts. Restart before you install Task Control again:"),
            out.waiting.join("\n")
        );
    }
    if !out.removed {
        let again = t!("The program is still there. You can run the uninstall again.");
        return format!("{text}\n\n{again}");
    }
    if !everything {
        let dir = place::current();
        let stays = tf!("Your history is still in {folder}.", folder = dir.display());
        text += &format!("\n\n{stays}");
    }
    let startup = t!(
        "Startup apps that you switched off stay off. You can switch them on in the Settings of \
         Windows."
    );
    format!("{text}\n\n{startup}")
}

/// Takes away every rule that Task Control made in Windows, without the history file. 0: done, 1:
/// something is left, 2: refused, nothing changed.
///
/// shortcut: a copy from another place without a window in this session is not found and goes on
/// running; look for who holds the file `lock` in the data folder, if that is ever seen.
pub fn restore(quiet: bool) -> i32 {
    if quiet && lang::now() != Lang::English {
        return lang::english(|| restore(quiet)); // for scripts
    }
    if !single::is_elevated() {
        return with_rights();
    }
    let _com = Com::new();
    let _ = single::enable_debug_privilege();
    let (mut done, mut left) = (Vec::new(), Vec::new());
    // Before the rules: ended in between, the next start must not count on the stored ones.
    let noted = reg::create(Root::Machine, STATE_KEY, false)
        .and_then(|_| reg::set_number(Root::Machine, STATE_KEY, RESTORED, 1));
    if let Err(e) = noted {
        left.push(format!(
            "{} {}",
            t!("The history could not be told."),
            plain(e)
        ));
    }
    // First, and before the copies end: they leave alone what is switched off.
    let replaced = taskmgr::state() == Redirect::On;
    let _ = redirect_off();
    // A running copy would go on ending disabled apps.
    left.extend(close(copies()).err());
    // Again, as a copy may have switched it on until it was closed.
    match redirect_off() {
        Ok(()) if replaced => done.push(t!("Windows Task Manager").into()),
        Ok(()) => {}
        Err(e) => left.push(e),
    }
    for (what, result) in block::remove_all() {
        match result {
            Ok(()) => done.push(what),
            Err(e) => left.push(format!("{what}: {e}")),
        }
    }
    let (list, still) = (done.join("\n"), left.join("\n"));
    let work = t!("These work as before again:");
    let not_all = t!("Not everything was restored.");
    let text = match (left.is_empty(), done.is_empty()) {
        (true, true) => t!("There was nothing to restore.").into(),
        (true, false) => format!("{work}\n\n{list}"),
        (false, true) => format!("{not_all}\n\n{still}"),
        (false, false) => format!("{not_all}\n\n{still}\n\n{work}\n\n{list}"),
    };
    tell(quiet, left.is_empty(), &text);
    i32::from(!left.is_empty())
}

const RESTORED: &str = "Restored"; // lang: no

/// `restore` ran since the last call, so the stored rules are void. True only once.
pub fn take_restored() -> bool {
    matches!(reg::number(Root::Machine, STATE_KEY, RESTORED), Ok(Some(1)))
        && reg::delete_value(Root::Machine, STATE_KEY, RESTORED).is_ok()
}

/// In `STATE_KEY`, only while an installation waits for the copy it has started.
const ALIVE: &str = "Alive"; // lang: no
const WAITS: u32 = 0;
const OPEN: u32 = 1;
const OFF: u32 = 2;
/// The window loop runs, and the history is still being opened: a large one is read, and copied
/// before it is changed.
const OPENING: u32 = 3;
/// It was closed in good order meanwhile.
const LEFT: u32 = 4;
/// Until its window loop runs.
const ALIVE_WAIT: Duration = Duration::from_secs(if cfg!(test) { 20 } else { 5 * 60 });
/// Until the history is open. No healthy one takes that long, not even on a slow disk. Who hangs for
/// good records nothing, so then the old version comes back.
const OPENING_WAIT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 2 * 60 * 60 });
/// How long no copy may run meanwhile. One that has crashed starts another one at once.
const ALONE: Duration = Duration::from_secs(5);

/// The running copy works: its window loop runs, and it knows whether the history is `open`, or
/// `None` while that is not decided. Tells the installation that waits for this, if there is one.
pub(crate) fn alive(open: Option<bool>) {
    match open {
        None => answer(&[WAITS], OPENING),
        Some(true) => answer(&[WAITS, OPENING], OPEN),
        Some(false) => answer(&[WAITS, OPENING], OFF),
    }
}

/// Says `now` if one of `after` was said last.
fn answer(after: &[u32], now: u32) {
    let m = Root::Machine;
    let said = |last: u32| after.contains(&last);
    if installed() && matches!(reg::number(m, STATE_KEY, ALIVE), Ok(Some(last)) if said(last)) {
        let _ = reg::set_number(m, STATE_KEY, ALIVE, now);
    }
}

/// The running copy has the show event.
pub fn started(shared: &Arc<Shared>) {
    taskmgr::started(shared);
}

/// First thing at every orderly end.
pub fn ended() {
    taskmgr::ended();
    // The user may close it while the history is opened, which is no fault of it.
    answer(&[OPENING], LEFT);
}

/// Starts the installed copy through its task, which needs no prompt, and shows its window.
/// False: not possible, or nothing answered.
pub(crate) fn start_by_task() -> bool {
    // Without the second check, a user who is no administrator any more would get a normal copy
    // from the task, which would run the task again, and so on.
    if !installed() || !single::can_elevate() {
        return false;
    }
    let _com = Com::new();
    task::run().is_ok() && show_window(10)
}

/// Somebody has opened a newer file than the installed one, which would open the old copy. Asks
/// whether to update, and returns the exit code when it was done. `None`: no such thing, or "No".
pub(crate) fn offer_update() -> Option<i32> {
    let old = reg::text(Root::Machine, ENTRY, "DisplayVersion").ok()??;
    if installed() || !newer(VERSION, &old) || !Path::new(EXE).exists() {
        return None;
    }
    let text = tf!(
        "Task Control {old} is installed. Update it to {new}?\n\nYour history and settings stay.",
        old = old,
        new = VERSION
    );
    let (text, title) = (wide(text), wide("Task Control"));
    // SAFETY: both texts end with NUL.
    let said = unsafe {
        let style = MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND;
        MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), style)
    };
    (said == IDYES).then(|| install(false))
}

/// Opened for the first time on this PC: installs it at once, and the installed copy opens with the
/// setup. False: this copy has to do, because it is installed, or cannot be, which was said then.
pub(crate) fn first_install() -> bool {
    // Without the rights, this is called again in the copy that has them.
    if installed() || Path::new(EXE).exists() || !single::is_elevated() {
        return false;
    }
    let done = put_in_with(|_| Ok(()), true);
    if let Err((_, why)) = &done {
        let what = t!("Task Control was not installed.");
        tell(false, false, &format!("{what}\n\n{why}"));
    }
    done.is_ok()
}

/// Marks the copy that `start_apart` starts.
pub(crate) const APART: &str = "--apart";

/// For the installed copy as the task starts it: starts another one with the same rights and is
/// done. Whoever may run the task may also stop it, which ends the process that the task started,
/// and any normal program of the user could do that. False: this copy has to do.
pub(crate) fn start_apart() -> bool {
    installed()
        && single::is_elevated()
        && Command::new(EXE)
            .arg(APART)
            .current_dir(DIR)
            .spawn()
            .is_ok()
}

/// The variables by which Windows and `cmd` find their own files.
pub(crate) fn windows_variables() -> Vec<(&'static str, String)> {
    let Some(system) = system_dir() else {
        return Vec::new();
    };
    let system = system.display().to_string();
    let windows = system.rsplit_once('\\').map_or("", |(w, _)| w);
    let drive = &windows[..2.min(windows.len())];
    vec![
        ("SystemRoot", windows.into()),
        ("windir", windows.into()),
        ("SystemDrive", drive.into()),
        // Not only for `cmd`: Windows itself looks here for the start menu.
        ("ProgramData", format!(r"{drive}\ProgramData")),
        ("ComSpec", format!(r"{system}\cmd.exe")),
        ("PATH", format!("{system};{windows}")),
    ]
}

fn system_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: plain call.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (1..buf.len())
        .contains(&len)
        .then(|| std::ffi::OsString::from_wide(&buf[..len]).into())
}

/// Runs this command again as administrator and passes its exit code on.
fn with_rights() -> i32 {
    let args = std::env::args_os().skip(1);
    // Without arguments it was a double click, and `offer_update` has asked already.
    let install = (args.len() == 0).then(|| "--install".into());
    let Some(process) = single::relaunch_with(args.chain(install)) else {
        return 2;
    };
    let mut code = 1;
    // SAFETY: the handle is ours.
    unsafe {
        WaitForSingleObject(*process, INFINITE);
        let _ = GetExitCodeProcess(*process, &mut code);
    }
    code as i32
}

/// False when who reads the output is gone.
pub(crate) fn tell(quiet: bool, good: bool, text: &str) -> bool {
    // Not `eprintln!`, which would crash then.
    let heard = writeln!(io::stderr(), "{text}").is_ok();
    if quiet {
        return heard;
    }
    let icon = if good {
        MB_ICONINFORMATION
    } else {
        MB_ICONERROR
    };
    let (text, title) = (wide(text), wide("Task Control"));
    // SAFETY: both texts end with NUL.
    unsafe {
        let (text, title) = (PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()));
        MessageBoxW(None, text, title, icon | MB_SETFOREGROUND);
    }
    heard
}

// ----- Install -----

/// What takes back each change that was made.
#[derive(Default)]
struct Undo {
    steps: Vec<Box<dyn FnOnce() -> Done>>,
    /// What the user has to know although it went well.
    notes: Rc<RefCell<Vec<String>>>,
}

impl Undo {
    /// Called before the change, so that a change that fails halfway is taken back too.
    fn add(&mut self, f: impl FnOnce() -> Done + 'static) {
        self.steps.push(Box::new(f));
    }

    /// Last change first. Goes on after a failure and returns what is left.
    fn run(self) -> Vec<String> {
        let back = self.steps.into_iter().rev();
        back.filter_map(|f| f().err()).collect()
    }
}

/// Before an update: whether the new copy opens its window. It does unless the user has closed that
/// of the old one, which goes on in the tray.
fn shows_window() -> bool {
    let class = wide(taskmgr::MAIN);
    // SAFETY: `class` ends with NUL.
    let window = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) };
    window.is_ok() || copies().is_empty()
}

#[cfg(test)]
fn put_in(at: impl Fn(char) -> Done) -> Result<(), (i32, String)> {
    put_in_with(at, true)
}

/// `at` is asked after each step, by its letter in the plan. Tests let it fail. `show`: the new copy
/// opens its window.
fn put_in_with(at: impl Fn(char) -> Done, show: bool) -> Result<(), (i32, String)> {
    let _com = Com::new();
    let _one = only_one().map_err(|text| (2, text))?;
    let mut undo = Undo::default();
    let Err(text) = steps(&mut undo, &at, show) else {
        return Ok(());
    };
    if undo.steps.is_empty() {
        return Err((2, text));
    }
    let notes = undo.notes.clone();
    let left = undo.run();
    let mut text = if left.is_empty() {
        format!("{text}\n\n{}", t!("Everything is as it was before."))
    } else {
        format!("{text}\n\n{} {}", t!("Still to do:"), left.join(" "))
    };
    for note in notes.borrow().iter() {
        text += &format!("\n\n{note}");
    }
    Err((1, text))
}

/// What takes back the steps e and g of an update, which has kept `exe` as `old`. If `exe` cannot
/// become the old version again, that one stays: there is no other.
fn old_version(
    old: &'static str,
    exe: &'static str,
) -> (impl FnOnce() -> Done, impl FnOnce() -> Done) {
    let stays = Rc::new(Cell::new(false));
    let keep = stays.clone();
    let e = move || if stays.get() { Ok(()) } else { remove(old) };
    let g = move || {
        replace(old, exe).map_err(|e| {
            keep.set(true);
            let kept = tf!(
                "The old version is kept as {file}. To go back to it, copy that file to another folder and start it there.",
                file = old
            );
            format!("{e} {kept}")
        })
    };
    (e, g)
}

/// A failure is undone. A power cut or a kill is not, and leaves this, in which nothing is half:
/// - a to e: the old version, installed as before. The new files beside it go at the next
///   installation (c) or removal; `UPDATE` already when `update` looks at it the next time.
/// - f: the same, but it was closed. It starts at the next sign-in, or when the user starts it.
/// - g to i: the new version, by one rename of a whole file that has run once (d). It starts in the
///   same way: the task names the same file. The old one is kept beside it as `OLD`, and the entry in
///   Installed apps may show the old number, both until the next installation.
/// - j: the same. The history is whole, as it was or changed, and `db::go_back` keeps it so. `ALIVE`
///   stays at `WAITS` or `OPENING` and the next start answers it, which nobody reads.
///
/// So after a power cut from g on, nothing goes back to the old version by itself.
fn steps(undo: &mut Undo, at: &dyn Fn(char) -> Done, show: bool) -> Done {
    // a. May we, and is this a good idea?
    if installed() {
        return Err(
            t!("This is the installed copy already. To update, start the new file.").into(),
        );
    }
    let _ = single::enable_debug_privilege(); // to see and end copies of other users
    if !session_is_ours() {
        return Err(t!("Sign in with the administrator account that will use Task Control, and install it there.").into());
    }
    let version = reg::text(Root::Machine, ENTRY, "DisplayVersion").map_err(plain)?;
    if version.as_deref().is_some_and(|v| newer(v, VERSION)) {
        return Err(t!("A newer version is installed. Uninstall it first.").into());
    }
    if leftovers::data_waits()? {
        return Err(t!("Restart the PC first. It still has to delete the old data of Task Control, and would delete the new data too.").into());
    }
    let old_task = task::xml().map_err(plain)?;
    let old_state = task::state().map_err(plain)?;
    at('a')?;

    // b. The folder. Its handle keeps it from being replaced, up to the end of all this.
    let (folder, new) = open_dir()?;
    undo.add(move || {
        drop(folder);
        if new {
            fs::remove_dir(DIR)
                .map_err(|e| format!("{} {e}", tf!("Delete the folder {folder}.", folder = DIR)))?;
        }
        Ok(())
    });
    at('b')?;

    // c. Our own bytes into it.
    remove(NEW)?;
    remove(OLD)?;
    let mut own = own_file()?;
    undo.add(|| remove(NEW));
    let size = copy_own(&mut own)
        .map_err(|e| format!("{} {e}", t!("The program could not be copied.")))?;
    drop(own);
    at('c')?;

    // d. Does Windows let it run?
    check_new()?;
    at('d')?;

    // e. Keep the old one.
    let update = Path::new(EXE).exists();
    let (undo_e, undo_g) = old_version(OLD, EXE);
    if update {
        undo.add(undo_e);
        fs::copy(EXE, OLD)
            .and_then(|_| OpenOptions::new().write(true).open(OLD)?.sync_all())
            .map_err(|e| format!("{} {e}", t!("The old version could not be kept.")))?;
    }
    at('e')?;

    // f. Close what runs.
    let running = copies();
    let (own, other) = running.iter().fold((false, false), |(own, other), c| {
        (own | c.installed, other | !c.installed)
    });
    undo.add(move || {
        if own {
            task::run().map_err(|_| t!("Start Task Control again.").to_string())?;
        }
        if other {
            return Err(t!("Task Control was running and was closed. Start it again.").into());
        }
        Ok(())
    });
    close(running)?;
    at('f')?;

    // g. The new one takes the place of the old one in one step.
    undo.add(move || {
        if update {
            undo_g()
        } else {
            for_5_s(|| remove(EXE))
        }
    });
    replace(NEW, EXE)?;
    at('g')?;

    // h. The task.
    undo.add(move || {
        let back = match old_task {
            Some((xml, _)) => task::register_xml(&xml),
            None => task::remove(),
        };
        back.map_err(|e| {
            format!(
                "{} {}",
                t!("The scheduled task could not be put back."),
                plain(e)
            )
        })
    });
    task::register(old_state.is_none_or(|s| s.at_logon)).map_err(|e| {
        format!(
            "{} {}",
            t!("The scheduled task could not be made."),
            plain(e)
        )
    })?;
    at('h')?;

    // i. What the user sees of it in Windows.
    let link = programs_dir()?.join(LINK);
    let old_size = reg::number(Root::Machine, ENTRY, "EstimatedSize").map_err(plain)?;
    let (new_link, new_restore) = (!link.exists(), !Path::new(RESTORE).exists());
    let to_undo = link.clone();
    undo.add(move || {
        if new_link {
            remove(&to_undo)?;
        }
        if new_restore {
            remove(RESTORE)?;
        }
        let entry = match version {
            Some(v) => write_entry(&v, old_size.unwrap_or(0)),
            None => reg::delete_key(Root::Machine, ENTRY),
        };
        entry.map_err(|e| {
            format!(
                "{} {}",
                t!("The entry in Installed apps is wrong."),
                plain(e)
            )
        })
    });
    write_entry(VERSION, (size / 1024) as u32).map_err(|e| {
        format!(
            "{} {}",
            t!("The entry in Installed apps could not be made."),
            plain(e)
        )
    })?;
    write_link(&link).map_err(|e| {
        format!(
            "{} {}",
            t!("The start menu entry could not be made."),
            plain(e)
        )
    })?;
    fs::write(RESTORE, RESTORE_TEXT).map_err(|e| {
        format!(
            "{} {e}",
            tf!("{file} could not be written.", file = RESTORE)
        )
    })?;
    at('i')?;

    // j. Start it the way it will always start.
    let before = look_at_history()?;
    let notes = undo.notes.clone();
    undo.add(move || {
        // In this order: the history is not given back while a copy uses it.
        // Again, as a copy that crashes at its end has started another one.
        for _ in 0..3 {
            close(copies().into_iter().filter(|c| c.installed).collect())?;
        }
        let _ = reg::delete_value(Root::Machine, STATE_KEY, ALIVE);
        if reg::values(Root::Machine, STATE_KEY).is_ok_and(|v| v.is_empty()) {
            let _ = reg::delete_key(Root::Machine, STATE_KEY);
        }
        if let Some(kept) = give_history_back(before)? {
            notes.borrow_mut().push(tf!(
                "What the new version has recorded is kept in {file}. You can delete that file.",
                file = kept.display()
            ));
        }
        Ok(())
    });
    reg::create(Root::Machine, STATE_KEY, false)
        .and_then(|_| reg::set_number(Root::Machine, STATE_KEY, ALIVE, WAITS))
        .map_err(|e| format!("{} {}", t!("The registry could not be written."), plain(e)))?;
    task::run().map_err(|e| format!("{} {}", t!("The installed copy did not start."), plain(e)))?;
    let answers = match show {
        true => show_window(15),
        false => within(15, single::running),
    };
    if !answers {
        return Err(t!("The installed copy started but did not answer.").into());
    }
    let said = || reg::number(Root::Machine, STATE_KEY, ALIVE).ok().flatten();
    let runs = || copies().iter().any(|c| c.installed);
    let end = wait_alive(said, runs, [ALIVE_WAIT, OPENING_WAIT], ALONE)?;
    // A history that is off for another reason was so before. One that was not open yet when the user
    // closed the copy is whole: the next start goes on with it.
    if end == OFF && before.goes_up() {
        return Err(t!("The installed copy could not take over the history.").into());
    }
    at('j')?;
    let _ = reg::delete_value(Root::Machine, STATE_KEY, ALIVE);
    let _ = remove(OLD); // otherwise the next installation does it
    Ok(())
}

/// Waits for `alive` and returns the end of it: `OPEN`, `OFF` or `LEFT`. `limits`: until something is
/// said, and until the history is open. The rounds are counted and not the time, which goes on while
/// the PC sleeps.
fn wait_alive(
    said: impl Fn() -> Option<u32>,
    runs: impl Fn() -> bool,
    limits: [Duration; 2],
    alone: Duration,
) -> Done<u32> {
    let (mut waited, mut gone) = (Duration::ZERO, Duration::ZERO);
    let mut last = None;
    loop {
        // What cannot be read now is as it was.
        last = said().or(last);
        // Looking at every process each time costs too much for hours.
        let (limit, round, why) = match last {
            Some(end @ (OPEN | OFF | LEFT)) => return Ok(end),
            Some(OPENING) => (
                limits[1],
                1000,
                t!("The installed copy started but did not get the history open in time."),
            ),
            _ => (
                limits[0],
                200,
                t!("The installed copy started but was not ready in time."),
            ),
        };
        if runs() {
            gone = Duration::ZERO;
        } else if gone >= alone {
            return Err(t!("The installed copy ended again right after its start.").into());
        }
        if waited >= limit {
            return Err(why.into());
        }
        let round = Duration::from_millis(round);
        std::thread::sleep(round);
        waited += round;
        gone += round;
    }
}

/// The data folder with its handles, between two copies: no other can start in it. `None`: there is
/// none that a copy would use. An error: that cannot be told now.
fn hold_history() -> Done<Option<(PathBuf, [Owned<HANDLE>; 2])>> {
    let mut held = None;
    for_5_s(|| match single::claim(&place::current(), false) {
        Folder::Held(dir, folder, lock) => {
            held = Some((dir, [folder, lock]));
            Ok(())
        }
        Folder::Busy => Err(t!("Another program is using the data folder of Task Control.").into()),
        Folder::Refused(why) => not_used(&place::current(), why),
    })?;
    Ok(held)
}

/// Fine if there is no such folder or no copy uses it. Where it is, or whether it can be used, may
/// also be what Windows does not say now.
fn not_used(dir: &Path, why: Why) -> Done {
    let gone = || matches!(fs::symlink_metadata(dir), Err(e) if e.kind() == ErrorKind::NotFound);
    match why {
        Why::Open if gone() => Ok(()),
        Why::Path | Why::Open | Why::Lock => {
            Err(t!("The data folder of Task Control cannot be opened now.").into())
        }
        Why::Link | Why::NotFolder | Why::Owner | Why::Rule | Why::Inherits => Ok(()),
    }
}

/// An error says nothing about the history, so the new version must not start with it.
fn look_at_history() -> Done<db::Before> {
    let Some((dir, _held)) = hold_history()? else {
        return Ok(db::Before::default());
    };
    let mut before = db::Before::default();
    for_5_s(|| {
        before = db::Before::look(&dir).map_err(|e| {
            format!(
                "{} {e}",
                t!("The history cannot be read now. Try again later.")
            )
        })?;
        Ok(())
    })?;
    Ok(before)
}

/// Returns where the history of the new version is now, if it is not the same one.
fn give_history_back(before: db::Before) -> Done<Option<PathBuf>> {
    let failed = |e: String| {
        let text = t!(
            "The history is complete, but the old version cannot open it. Install the new version \
             again to use it."
        );
        format!("{text} {e}")
    };
    match hold_history().map_err(failed)? {
        // Each try leaves it whole.
        Some((dir, _held)) => {
            let mut kept = None;
            for_5_s(|| {
                kept = db::go_back(&dir, before).map_err(|e| failed(e.to_string()))?;
                Ok(())
            })?;
            Ok(kept)
        }
        None => Ok(None),
    }
}

/// Creates the folder or opens the one that is there. Someone else's folder is refused: whoever
/// may change it could change the program too. True: it is new.
pub(crate) fn open_dir() -> Done<(Owned<HANDLE>, bool)> {
    let (folder, new) = single::open_folder(Path::new(DIR), DIR_SDDL).map_err(|why| match why {
        Why::Link => tf!(
            "The folder {folder} is a link to another place. Delete it and try again.",
            folder = DIR
        ),
        Why::NotFolder => tf!(
            "The folder {folder} is a file. Delete it and try again.",
            folder = DIR
        ),
        why => tf!(
            "The folder {folder} could not be opened ({why}).",
            folder = DIR,
            why = format!("{why:?}")
        ),
    })?;
    let want = Sd::parse(DIR_SDDL).and_then(|sd| sd.describe());
    if want.is_none() || single::describe_handle(*folder, SE_FILE_OBJECT) != want {
        drop(folder);
        if new {
            let _ = fs::remove_dir(DIR);
        }
        return Err(tf!(
            "The folder {folder} was not made by Task Control or has other rights. Delete it and try again.",
            folder = DIR
        ));
    }
    Ok((folder, new))
}

/// The file this process runs from, which nobody can change while it is open. The path it was
/// started by may lead to another one: a running file can be renamed, and a new one put in its
/// place. So Windows is asked for its present name, and again once the file is held.
/// A trick with a hard link still gets past this, but gains nothing: who can do that can also change
/// the file before the user allows it to start.
fn own_file() -> Done<File> {
    let name = running_file()?;
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(format!(r"\\?\GLOBALROOT{name}"))
        .map_err(|e| format!("{} {e}", t!("The program file could not be read.")))?;
    if running_file()? != name {
        return Err(t!("The program file was moved. Start it again.").into());
    }
    Ok(file)
}

/// Such as `\Device\HarddiskVolume3\Users\me\taskcontrol.exe`.
fn running_file() -> Done<String> {
    let mut buf = [0u16; 1024];
    // SAFETY: our own module stays loaded.
    let len = unsafe {
        let base = GetModuleHandleW(None).map_err(plain)?;
        GetMappedFileNameW(GetCurrentProcess(), base.0 as *const c_void, &mut buf) as usize
    };
    if len == 0 || len >= buf.len() {
        return Err(t!("Windows did not say where the program file is.").into());
    }
    String::from_utf16(&buf[..len]).map_err(|e| e.to_string())
}

/// Only the bytes. `CopyFile` would also copy the "from the internet" mark. Returns the size.
fn copy_own(own: &mut File) -> io::Result<u64> {
    let mut new = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_NONE.0)
        .open(NEW)?;
    let size = io::copy(own, &mut new)?;
    new.sync_all()?;
    Ok(size)
}

/// Starts the new file once, before anything depends on it.
fn check_new() -> Done {
    let blocked = |e: String| {
        format!(
            "{} {e}",
            t!("Windows or a virus scanner does not let it run.")
        )
    };
    let mut child = Command::new(NEW)
        .arg("--version")
        .current_dir(DIR)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| blocked(e.to_string()))?;
    let end = Instant::now() + Duration::from_secs(10);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(blocked(t!("It did not answer.").into()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child
        .wait_with_output()
        .map_err(|e| blocked(e.to_string()))?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != VERSION {
        return Err(blocked(tf!("It ended with {code}.", code = out.status)));
    }
    Ok(())
}

fn write_entry(version: &str, size_kb: u32) -> windows::core::Result<()> {
    // lang: no
    let m = Root::Machine;
    reg::create(m, ENTRY, false)?;
    for (name, value) in [
        ("DisplayName", "Task Control"),
        ("DisplayVersion", version),
        ("DisplayIcon", EXE),
        ("InstallLocation", DIR),
        ("UninstallString", &format!("\"{EXE}\" --uninstall")),
        (
            "QuietUninstallString",
            &format!("\"{EXE}\" --uninstall --quiet"),
        ),
    ] {
        reg::set_text(m, ENTRY, name, value)?;
    }
    for (name, value) in [("EstimatedSize", size_kb), ("NoModify", 1), ("NoRepair", 1)] {
        reg::set_number(m, ENTRY, name, value)?;
    }
    Ok(())
}

/// The start menu of all users: only administrators can write there.
fn programs_dir() -> Done<PathBuf> {
    known_folder(&FOLDERID_CommonPrograms).map_err(|e| {
        format!(
            "{} {}",
            t!("Windows did not say where the start menu is."),
            plain(e)
        )
    })
}

fn known_folder(id: &GUID) -> windows::core::Result<PathBuf> {
    // SAFETY: Windows allocates the text, and it is freed once.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let dir = std::ffi::OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0 as *const c_void));
        Ok(dir.into())
    }
}

fn write_link(path: &Path) -> windows::core::Result<()> {
    let (exe, dir, path) = (wide(EXE), wide(DIR), wide(path));
    // SAFETY: COM calls; the texts end with NUL.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(exe.as_ptr()))?;
        link.SetWorkingDirectory(PCWSTR(dir.as_ptr()))?;
        link.cast::<IPersistFile>()?
            .Save(PCWSTR(path.as_ptr()), true)
    }
}

// ----- Uninstall -----

/// What the uninstallation does, in this order.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    /// The stand-in for Task Manager.
    Redirect,
    /// Running copies.
    Close,
    /// Disabled apps and blocked networks.
    Rules,
    Driver,
    /// The scheduled task and the start menu.
    Entries,
    /// History, settings and all other data.
    History,
    Program,
}

#[derive(Default, PartialEq, Debug)]
struct Outcome {
    /// The program is gone, up to the file that this process runs from.
    removed: bool,
    failed: Vec<String>,
    notes: Vec<String>,
    /// In use, and gone after a restart.
    waiting: Vec<String>,
}

/// `run` does a step and may return a note for the user. The program goes last, and only if
/// everything is undone that needs it for that.
fn run_steps(everything: bool, run: &mut dyn FnMut(Step) -> Done<Option<String>>) -> Outcome {
    use Step::*;
    let mut out = Outcome::default();
    let mut undone = true;
    for step in [Redirect, Close, Rules, Driver, Entries, History, Program] {
        if (step == History && !everything) || (step == Program && !undone) {
            continue;
        }
        match run(step) {
            Ok(note) => {
                out.notes.extend(note);
                out.removed = step == Program;
            }
            Err(e) => {
                out.failed.push(e);
                match step {
                    Redirect | Close => break,
                    History => {}
                    _ => undone = false,
                }
            }
        }
    }
    out
}

/// Everything but what this process itself keeps open: its own file and the folder around it. The
/// handle returned keeps another installation from starting in between. An error means that the
/// installation was left as it is. `at` is asked after each step; tests let it fail.
fn take_out(
    everything: bool,
    at: &dyn Fn(Step) -> Done,
) -> Result<(Owned<HANDLE>, Outcome), String> {
    let _com = Com::new();
    let one = only_one()?;
    let _ = single::enable_debug_privilege();
    // What cannot be read counts as there: its step says what is wrong. Data alone counts if it is
    // to go: after a removal that kept it, this is the way to delete it.
    let there = !matches!(task::xml(), Ok(None))
        || !matches!(reg::text(Root::Machine, ENTRY, "DisplayName"), Ok(None))
        || fs::symlink_metadata(DIR).is_ok()
        || driver_is_marked()
        || (everything && !leftovers::data_found().is_empty());
    if !there {
        // After a crash it may still be there, and nothing would open for Task Manager.
        redirect_off()?;
        return Err(t!("It is not installed.").into());
    }
    let own = copies().iter().any(|c| c.installed);
    let mut waiting = Vec::new();
    let mut out = run_steps(everything, &mut |step| {
        let note = do_step(step, everything, &mut waiting).and_then(|note| at(step).map(|()| note));
        // Nothing was removed yet, so the user gets the program back.
        if step == Step::Close && own && note.is_err() && task::run().is_err() {
            return note.map_err(|e| format!("{e} {}", t!("Start Task Control again.")));
        }
        note
    });
    if out.removed {
        let mut others = Vec::new();
        for found in leftovers::look_again(everything) {
            // Both have it word for word, in any language: a path, or `leftovers::DRIVER`.
            let named = |list: &[String]| list.iter().any(|text| text.contains(&found.what));
            if named(&waiting) || named(&out.failed) {
                continue;
            }
            if found.ours {
                out.failed
                    .push(tf!("{what} is still there.", what = found.what));
            } else {
                others.push(found.what);
            }
        }
        if !others.is_empty() {
            let text = t!(
                "Windows made these files when a program with our name crashed. They belong to \
                 another user or do not say which program it was, so they were not deleted:"
            );
            out.notes.push(format!("{text}\n{}", others.join("\n")));
        }
    }
    out.waiting = waiting;
    Ok((one, out))
}

fn do_step(step: Step, everything: bool, waiting: &mut Vec<String>) -> Done<Option<String>> {
    match step {
        Step::Redirect => redirect_off()?,
        Step::Close => {
            close(copies())?;
            // Again, as a copy may have switched it on until it was closed.
            redirect_off()?;
            // A copy that was ended by force leaves it running until the PC restarts.
            etw::stop_all();
        }
        Step::Rules => {
            let rules = block::remove_all().into_iter();
            let left = rules.filter_map(|(what, r)| Some(format!("{what}: {}", r.err()?)));
            all_done(left)
                .map_err(|e| format!("{} {e}", t!("Apps are still disabled or blocked.")))?;
        }
        Step::Driver => {
            if driver_waits(driver::remove())? {
                waiting.push(lang::get(leftovers::DRIVER).into());
            }
        }
        Step::Entries => {
            let task = task::remove().map_err(|e| {
                format!(
                    "{} {}",
                    t!("The scheduled task could not be removed."),
                    plain(e)
                )
            });
            let link = programs_dir().and_then(|dir| remove(dir.join(LINK)));
            all_done([task, link].into_iter().filter_map(Result::err))?;
        }
        Step::History => {
            let mut left: Vec<_> = leftovers::delete_reports().err().into_iter().collect();
            let mut notes = Vec::new();
            for dir in place::all() {
                match leftovers::delete_data(&dir, waiting) {
                    Ok(note) => notes.extend(note),
                    Err(e) => left.push(e),
                }
            }
            all_done(left.into_iter())?;
            return Ok((!notes.is_empty()).then(|| notes.join("\n\n")));
        }
        Step::Program => return remove_program(everything),
    }
    Ok(None)
}

fn all_done(left: impl Iterator<Item = String>) -> Done {
    let left: Vec<_> = left.collect();
    if left.is_empty() {
        return Ok(());
    }
    Err(left.join(" "))
}

/// Off, and looked at again.
fn redirect_off() -> Done {
    let failed = t!("Windows Task Manager is still replaced.");
    taskmgr::set(false).map_err(|e| format!("{failed} {e}"))?;
    if taskmgr::state() == Redirect::On {
        return Err(failed.into());
    }
    Ok(())
}

/// `driver::remove` touches only a driver that is surely ours and that nobody else uses. True: it
/// is gone after a restart.
fn driver_waits(done: Done<Removal>) -> Done<bool> {
    let failed = |why: String| {
        let driver = lang::get(leftovers::DRIVER);
        format!("{} {why}", tf!("{what} was not removed.", what = driver))
    };
    match done.map_err(failed)? {
        Removal::Removed | Removal::NotOurs => Ok(false),
        Removal::AfterRestart => Ok(true),
        Removal::InUse => Err(failed(
            t!("Another program is using it. Close that program.").into(),
        )),
    }
}

fn driver_is_marked() -> bool {
    let mark = reg::number(Root::Machine, STATE_KEY, driver::MARK);
    matches!(mark, Ok(Some(1)))
}

/// The files, our key and, last, the entry in Installed apps, by which this can be run again. Where
/// the data is stays noted, unless everything goes: a later installation goes on with it.
fn remove_program(everything: bool) -> Done<Option<String>> {
    // Held open, so that the names below mean our files in our folder.
    let folder = match fs::symlink_metadata(DIR) {
        Ok(_) => Some(open_dir()?.0),
        Err(_) => None,
    };
    for file in [NEW, OLD, UPDATE, RESTORE] {
        for_5_s(|| remove(file))?;
    }
    // A driver that waits for a restart may keep its mark: by it, a new installation or another
    // uninstall knows that the rest is ours.
    let failed = |e: String| {
        let key = format!(r"HKEY_LOCAL_MACHINE\{STATE_KEY}");
        format!(
            "{} {e}",
            tf!("The registry key {key} could not be deleted.", key = key)
        )
    };
    if everything {
        place::forget().map_err(failed)?;
    }
    if !driver_is_marked() {
        // Not `place::is_noted`, which also says no when the key cannot be read.
        let values = reg::values(Root::Machine, STATE_KEY).map_err(|e| failed(plain(e)))?;
        if values.iter().any(|v| place::VALUES.contains(&v.as_str())) {
            for name in values {
                if !place::VALUES.contains(&name.as_str()) {
                    let gone = reg::delete_value(Root::Machine, STATE_KEY, &name);
                    gone.map_err(|e| failed(plain(e)))?;
                }
            }
        } else {
            reg::delete_key(Root::Machine, STATE_KEY).map_err(|e| failed(plain(e)))?;
        }
    }
    if !installed() {
        for_5_s(|| remove(EXE))?;
    }
    reg::delete_key(Root::Machine, ENTRY).map_err(|e| {
        let e = plain(e);
        format!(
            "{} {e}",
            t!("The entry in Installed apps could not be removed.")
        )
    })?;
    drop(folder);
    if installed() {
        return Ok(None); // see `delete_after_us`
    }
    let _ = fs::remove_dir(DIR);
    let stays = fs::symlink_metadata(DIR).is_ok();
    Ok(stays.then(|| {
        tf!(
            "The folder {folder} stays, because other files are in it.",
            folder = DIR
        )
    }))
}

/// A running program cannot delete its own file, so `cmd` does it once we are gone: exactly this
/// file, then the folder if it is empty. Not at the next restart, when it would hit a new
/// installation. `/d`: no commands that the user's registry has for every `cmd`.
fn delete_after_us(dir: &str, exe: &str) -> Done {
    let system = system_dir().ok_or(t!("Windows did not say where it is."))?;
    let ping = system.join("PING.EXE");
    // lang: no
    let line = format!(
        "for /l %i in (1,1,20) do (del /f /q \"{exe}\" & if not exist \"{exe}\" (rd \"{dir}\" & exit) \
         else \"{}\" -n 2 127.0.0.1)",
        ping.display()
    );
    Command::new(system.join("cmd.exe"))
        .raw_arg(format!("/d /e:on /v:off /s /c \"{line}\""))
        .current_dir(&system)
        .env_clear()
        .envs(windows_variables())
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

// ----- Running copies -----

struct Running {
    process: Owned<HANDLE>,
    window: Option<HWND>,
    installed: bool,
}

/// Every other running copy: those with a controller window in this session, and those of the
/// installed file in any session. Only processes with administrator rights: every real copy has
/// them, and a normal program could give its window our class name.
fn copies() -> Vec<Running> {
    let mut windows = Vec::new();
    let class = wide(CLASS);
    let mut last = None;
    // SAFETY: plain calls; `class` ends with NUL.
    while let Ok(hwnd) =
        unsafe { FindWindowExW(None, last, PCWSTR(class.as_ptr()), PCWSTR::null()) }
    {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        windows.push((pid, hwnd));
        last = Some(hwnd);
    }
    let mut pids = vec![0u32; 16_384];
    let mut len = 0;
    let size = size_of_val(&pids[..]) as u32;
    // SAFETY: `size` is the size of the buffer.
    let listed = unsafe { EnumProcesses(pids.as_mut_ptr(), size, &mut len) }.is_ok();
    pids.truncate(if listed { len as usize / 4 } else { 0 });
    // Also if the list is missing.
    pids.extend(windows.iter().map(|w| w.0));
    pids.sort_unstable();
    pids.dedup();

    let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
    let mut found = Vec::new();
    for pid in pids {
        if pid == std::process::id() {
            continue;
        }
        // SAFETY: the handle is closed once. While it is open, the process ID stays taken.
        let Ok(process) = (unsafe { OpenProcess(rights, false, pid).map(|h| Owned::new(h)) })
        else {
            continue;
        };
        let installed = image(&process).is_some_and(|i| is_exe(&i));
        let window = windows.iter().find(|w| w.0 == pid).map(|w| w.1);
        if (installed || window.is_some()) && single::process_elevated(*process) {
            found.push(Running {
                process,
                window,
                installed,
            });
        }
    }
    found
}

fn image(process: &HANDLE) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let to = PWSTR(buf.as_mut_ptr());
    // SAFETY: `len` is the size of `buf`.
    unsafe { QueryFullProcessImageNameW(*process, PROCESS_NAME_WIN32, to, &mut len) }.ok()?;
    Some(std::ffi::OsString::from_wide(&buf[..len as usize]).into())
}

/// Asks each copy to end, so that it stores what it has. After 10 seconds, or if it has no window
/// here, the installed one is ended. A copy from another place is the user's to close.
fn close(copies: Vec<Running>) -> Done {
    for window in copies.iter().filter_map(|c| c.window) {
        // SAFETY: plain call; a window that is gone makes it fail.
        let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    let end = Instant::now() + Duration::from_secs(10);
    let ends = |c: &Running, by: Instant| {
        let ms = by.saturating_duration_since(Instant::now()).as_millis();
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(*c.process, ms as u32) == WAIT_OBJECT_0 }
    };
    let mut stays = false;
    for c in &copies {
        if c.window.is_some() && ends(c, end) {
            continue;
        }
        if c.installed {
            // SAFETY: the handle is open.
            let _ = unsafe { TerminateProcess(*c.process, 1) };
            stays |= !ends(c, Instant::now() + Duration::from_secs(5));
        } else {
            stays = true;
        }
    }
    if stays {
        return Err(
            t!("A running copy of Task Control does not close. End it and try again.").into(),
        );
    }
    Ok(())
}

/// Waits for a running copy and asks it for its window.
fn show_window(seconds: u64) -> bool {
    within(seconds, single::signal)
}

/// Waits until a running copy is found by `asks`. Rounds are counted, as in `wait_alive`.
fn within(seconds: u64, asks: fn(&str) -> bool) -> bool {
    for _ in 0..seconds * 10 {
        if asks(SHOW_EVENT) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    asks(SHOW_EVENT)
}

// ----- Helpers -----

/// Already gone is fine. Deletes a link itself, never what it points to.
pub(crate) fn remove(path: impl AsRef<Path>) -> Done {
    match fs::remove_file(&path) {
        Err(e) if !matches!(e.kind(), ErrorKind::NotFound) => Err(format!(
            "{} {e}",
            tf!(
                "{file} could not be deleted.",
                file = path.as_ref().display()
            )
        )),
        _ => Ok(()),
    }
}

fn replace(from: &str, to: &str) -> Done {
    let (a, b) = (wide(from), wide(to));
    for_5_s(|| {
        let how = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
        // SAFETY: both names end with NUL.
        unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), how) }.map_err(|e| {
            format!(
                "{} {}",
                tf!("{file} could not be replaced.", file = to),
                plain(e)
            )
        })
    })
}

/// A virus scanner, or a program that has just ended, may hold a file for a moment.
pub(crate) fn for_5_s(mut f: impl FnMut() -> Done) -> Done {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match f() {
            Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(100)),
            done => return done,
        }
    }
}

/// One installation or removal at a time. The handle is passed on to the programs we start: see
/// `delete_after_us`.
fn only_one() -> Done<Owned<HANDLE>> {
    let name = wide(MUTEX);
    let sd = Sd::parse("D:P(A;;GA;;;BA)(A;;GA;;;SY)").ok_or(t!("Windows refused our rights."))?;
    let mut sa = sd.attributes();
    sa.bInheritHandle = true.into();
    // SAFETY: `sa` points into `sd`, which outlives the call. The handle is closed once.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let made = CreateMutexW(Some(&sa), false, PCWSTR(name.as_ptr())).map(|h| Owned::new(h));
        match made {
            Ok(h) if GetLastError() != ERROR_ALREADY_EXISTS => Ok(h),
            _ => Err(t!("Task Control is being installed or removed already.").into()),
        }
    }
}

/// The user of this process is the one who is signed in here. With the password of another
/// administrator, the task would be for that account and never start.
pub(crate) fn session_is_ours() -> bool {
    let (Some(domain), Some(name)) = (session_text(WTSDomainName), session_text(WTSUserName))
    else {
        return false;
    };
    single::user_name()
        .is_ok_and(|(d, n)| d.eq_ignore_ascii_case(&domain) && n.eq_ignore_ascii_case(&name))
}

fn session_text(what: WTS_INFO_CLASS) -> Option<String> {
    let (mut text, mut len) = (PWSTR::null(), 0);
    // SAFETY: Windows allocates the text, and it is freed once.
    unsafe {
        WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, what, &mut text, &mut len).ok()?;
        let s = String::from_utf16_lossy(text.as_wide());
        WTSFreeMemory(text.0 as *mut c_void);
        Some(s)
    }
}

/// `a` is a later version than `b`. Versions are numbers with dots.
fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u32> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) > parts(b)
}

pub(crate) fn plain(e: windows::core::Error) -> String {
    let text = e.message();
    if text.is_empty() {
        tf!("Error {code}.", code = format!("{:#x}", e.code().0))
    } else {
        text
    }
}

/// COM on this thread, as long as it lives.
pub(crate) struct Com(bool);

impl Com {
    pub fn new() -> Com {
        // SAFETY: undone on drop, on the same thread.
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: goes with the call above.
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
