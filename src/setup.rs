//! Install, update and uninstall. Every name is a constant and no path comes from the environment,
//! which any normal program of the user can change.
//!
//! The program runs as administrator from now on, so its folder and its task may be changed by
//! administrators only, and every step of the installation can be undone.

pub mod task;
pub mod taskmgr;

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{Interface, Owned, PCWSTR, PWSTR};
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
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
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
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, MessageBoxW, PostMessageW, MB_ICONERROR,
    MB_ICONINFORMATION, MB_SETFOREGROUND, WM_CLOSE,
};

use crate::block;
use crate::recorder::Shared;
use crate::reg::{self, Root};
use crate::single::{self, wide, Sd, Why, DATA_DIR, SHOW_EVENT};

/// A name that Windows knows us by. Tests get their own, so none can touch the real program.
macro_rules! name {
    ($name:literal, $rest:literal) => {
        if cfg!(test) {
            concat!($name, " Test", $rest)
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
const RESTORE: &str = name!(
    r"C:\Program Files\Task Control",
    r"\restore-task-manager.reg"
);
const LINK: &str = name!("Task Control", ".lnk");
const ENTRY: &str = name!(
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Task Control",
    ""
);
const MUTEX: &str = name!(r"Global\TaskControl.Setup", "");

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Administrators and SYSTEM change the folder, users may read and start what is in it.
const DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)";
/// Takes away the value that sends Task Manager to us, and nothing else.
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
    match put_in(|_| Ok(())) {
        Ok(()) => {
            tell(
                quiet,
                true,
                "Task Control is installed. It starts when you sign in.",
            );
            0
        }
        Err((code, text)) => {
            tell(
                quiet,
                false,
                &format!("Task Control was not installed.\n\n{text}"),
            );
            code
        }
    }
}

/// Removes the program and keeps the history. Exit codes as for `install`, but what was removed
/// before a failure stays removed: run it again.
pub fn uninstall(quiet: bool) -> i32 {
    if !single::is_elevated() {
        return with_rights();
    }
    // After a crash it is still there, and without the program nothing would open for Task Manager.
    if let Err(e) = taskmgr::set(false) {
        tell(
            quiet,
            false,
            &format!("Task Control was not removed.\n\n{e}"),
        );
        return 1;
    }
    match take_out() {
        Ok(_one) => {
            tell(
                quiet,
                true,
                &format!("Task Control was removed. Your history is still in {DATA_DIR}."),
            );
            // Last, because it tries for a short time only. It keeps `_one` open until it is done.
            if installed() {
                if let Err(e) = delete_after_us(DIR, EXE) {
                    tell(
                        quiet,
                        false,
                        &format!("Delete the folder {DIR} yourself. {e}"),
                    );
                    return 1;
                }
            }
            0
        }
        Err((code, text)) => {
            tell(
                quiet,
                false,
                &format!("Task Control was not removed.\n\n{text}"),
            );
            code
        }
    }
}

/// Takes away every rule that Task Control made in Windows, without the history file. 0: done, 1:
/// something is left, 2: refused, nothing changed.
///
/// shortcut: only the stand-in for Task Manager, disabled apps and blocked networks, and a copy
/// without a window here may go on running, until the complete uninstall is there.
pub fn restore(quiet: bool) -> i32 {
    if !single::is_elevated() {
        return with_rights();
    }
    let _com = Com::new();
    let _ = single::enable_debug_privilege();
    let mut left = Vec::new();
    // Before the rules: ended in between, the next start must not count on the stored ones.
    let noted = reg::create(Root::Machine, STATE_KEY, false)
        .and_then(|_| reg::set_number(Root::Machine, STATE_KEY, RESTORED, 1));
    if let Err(e) = noted {
        left.push(format!("The history could not be told. {}", plain(e)));
    }
    // First, and before the copies end: they leave alone what is switched off.
    let _ = taskmgr::set(false);
    // A running copy would go on ending disabled apps.
    left.extend(close(copies()).err());
    // Again, as a copy may have switched it on until it was closed.
    left.extend(taskmgr::set(false).err());
    let rules = block::remove_all();
    let count = rules.len();
    for (what, result) in rules {
        match result {
            Ok(()) => eprintln!("Removed: {what}"),
            Err(e) => left.push(format!("{what}: {e}")),
        }
    }
    let text = match (left.is_empty(), count) {
        (true, 0) => "There was nothing to restore.".into(),
        (true, _) => "All apps may start and use the network again.".into(),
        _ => format!("Not everything was restored.\n\n{}", left.join("\n")),
    };
    tell(quiet, left.is_empty(), &text);
    i32::from(!left.is_empty())
}

const RESTORED: &str = "Restored";

/// `restore` ran since the last call, so the stored rules are void. True only once.
pub fn take_restored() -> bool {
    matches!(reg::number(Root::Machine, STATE_KEY, RESTORED), Ok(Some(1)))
        && reg::delete_value(Root::Machine, STATE_KEY, RESTORED).is_ok()
}

/// The running copy has the show event.
pub fn started(shared: &Arc<Shared>) {
    taskmgr::started(shared);
}

/// First thing at every orderly end.
pub fn ended() {
    taskmgr::ended();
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
    let Some(process) = single::relaunch() else {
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

fn tell(quiet: bool, good: bool, text: &str) {
    eprintln!("{text}");
    if quiet {
        return;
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
}

// ----- Install -----

/// What takes back each change that was made.
#[derive(Default)]
struct Undo(Vec<Box<dyn FnOnce() -> Done>>);

impl Undo {
    /// Called before the change, so that a change that fails halfway is taken back too.
    fn add(&mut self, f: impl FnOnce() -> Done + 'static) {
        self.0.push(Box::new(f));
    }

    /// Last change first. Goes on after a failure and returns what is left.
    fn run(self) -> Vec<String> {
        let back = self.0.into_iter().rev();
        back.filter_map(|f| f().err()).collect()
    }
}

/// `at` is asked after each step, by its letter in the plan. Tests let it fail.
fn put_in(at: impl Fn(char) -> Done) -> Result<(), (i32, String)> {
    let _com = Com::new();
    let _one = only_one().map_err(|text| (2, text))?;
    let mut undo = Undo::default();
    let Err(text) = steps(&mut undo, &at) else {
        return Ok(());
    };
    if undo.0.is_empty() {
        return Err((2, text));
    }
    let left = undo.run();
    Err((
        1,
        if left.is_empty() {
            format!("{text}\n\nEverything is as it was before.")
        } else {
            format!("{text}\n\nStill to do: {}", left.join(" "))
        },
    ))
}

fn steps(undo: &mut Undo, at: &dyn Fn(char) -> Done) -> Done {
    // a. May we, and is this a good idea?
    if installed() {
        return Err("This is the installed copy already. To update, start the new file.".into());
    }
    let _ = single::enable_debug_privilege(); // to see and end copies of other users
    if !session_is_ours() {
        return Err("Sign in with the administrator account that will use Task Control, and install it there.".into());
    }
    let version = reg::text(Root::Machine, ENTRY, "DisplayVersion").map_err(plain)?;
    if version.as_deref().is_some_and(|v| newer(v, VERSION)) {
        return Err("A newer version is installed. Uninstall it first.".into());
    }
    let old_task = task::xml().map_err(plain)?;
    let old_state = task::state().map_err(plain)?;
    at('a')?;

    // b. The folder. Its handle keeps it from being replaced, up to the end of all this.
    let (folder, new) = open_dir()?;
    undo.add(move || {
        drop(folder);
        if new {
            fs::remove_dir(DIR).map_err(|e| format!("Delete the folder {DIR}. {e}"))?;
        }
        Ok(())
    });
    at('b')?;

    // c. Our own bytes into it.
    remove(NEW)?;
    remove(OLD)?;
    let mut own = own_file()?;
    undo.add(|| remove(NEW));
    let size = copy_own(&mut own).map_err(|e| format!("The program could not be copied. {e}"))?;
    drop(own);
    at('c')?;

    // d. Does Windows let it run?
    check_new()?;
    at('d')?;

    // e. Keep the old one.
    let update = Path::new(EXE).exists();
    if update {
        undo.add(|| remove(OLD));
        fs::copy(EXE, OLD).map_err(|e| format!("The old version could not be kept. {e}"))?;
    }
    at('e')?;

    // f. Close what runs.
    let running = copies();
    let (own, other) = running.iter().fold((false, false), |(own, other), c| {
        (own | c.installed, other | !c.installed)
    });
    undo.add(move || {
        if own {
            task::run().map_err(|_| "Start Task Control again.".to_string())?;
        }
        if other {
            return Err("Task Control was running and was closed. Start it again.".into());
        }
        Ok(())
    });
    close(running)?;
    at('f')?;

    // g. The new one takes the place of the old one in one step.
    undo.add(move || {
        if update {
            replace(OLD, EXE)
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
        back.map_err(|e| format!("The scheduled task could not be put back. {}", plain(e)))
    });
    task::register(old_state.is_none_or(|s| s.at_logon))
        .map_err(|e| format!("The scheduled task could not be made. {}", plain(e)))?;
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
        entry.map_err(|e| format!("The entry in Installed apps is wrong. {}", plain(e)))
    });
    write_entry(VERSION, (size / 1024) as u32).map_err(|e| {
        format!(
            "The entry in Installed apps could not be made. {}",
            plain(e)
        )
    })?;
    write_link(&link)
        .map_err(|e| format!("The start menu entry could not be made. {}", plain(e)))?;
    fs::write(RESTORE, RESTORE_TEXT).map_err(|e| format!("{RESTORE} could not be written. {e}"))?;
    at('i')?;

    // j. Start it the way it will always start.
    undo.add(|| close(copies().into_iter().filter(|c| c.installed).collect()));
    task::run().map_err(|e| format!("The installed copy did not start. {}", plain(e)))?;
    if !show_window(15) {
        return Err("The installed copy started but did not answer.".into());
    }
    at('j')?;
    let _ = remove(OLD); // otherwise the next installation does it
    Ok(())
}

/// Creates the folder or opens the one that is there. Someone else's folder is refused: whoever
/// may change it could change the program too. True: it is new.
fn open_dir() -> Done<(Owned<HANDLE>, bool)> {
    let refused = |why: &str| format!("The folder {DIR} {why}. Delete it and try again.");
    let (folder, new) = single::open_folder(Path::new(DIR), DIR_SDDL).map_err(|why| match why {
        Why::Link => refused("is a link to another place"),
        Why::NotFolder => refused("is a file"),
        why => format!("The folder {DIR} could not be opened ({why:?})."),
    })?;
    let want = Sd::parse(DIR_SDDL).and_then(|sd| sd.describe());
    if want.is_none() || single::describe_handle(*folder, SE_FILE_OBJECT) != want {
        drop(folder);
        if new {
            let _ = fs::remove_dir(DIR);
        }
        return Err(refused("was not made by Task Control or has other rights"));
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
        .map_err(|e| format!("The program file could not be read. {e}"))?;
    if running_file()? != name {
        return Err("The program file was moved. Start it again.".into());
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
        return Err("Windows did not say where the program file is.".into());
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
    let blocked = |e: String| format!("Windows or a virus scanner does not let it run. {e}");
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
            return Err(blocked("It did not answer.".into()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child
        .wait_with_output()
        .map_err(|e| blocked(e.to_string()))?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != VERSION {
        return Err(blocked(format!("It ended with {}.", out.status)));
    }
    Ok(())
}

fn write_entry(version: &str, size_kb: u32) -> windows::core::Result<()> {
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
    // SAFETY: Windows allocates the text, and it is freed once.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_CommonPrograms, KF_FLAG_DEFAULT, None)
            .map_err(|e| format!("Windows did not say where the start menu is. {}", plain(e)))?;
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

/// Everything but what this process itself keeps open: its own file and the folder around it. The
/// handle returned keeps another installation from starting in between.
fn take_out() -> Result<Owned<HANDLE>, (i32, String)> {
    let refused = |text| (2, text);
    let failed = |text| (1, format!("{text}\n\nTry to uninstall again."));
    let _com = Com::new();
    let one = only_one().map_err(refused)?;
    let _ = single::enable_debug_privilege();
    let task = task::xml().map_err(|e| refused(plain(e)))?;
    let entry = reg::text(Root::Machine, ENTRY, "DisplayName").map_err(|e| refused(plain(e)))?;
    let dir = fs::symlink_metadata(DIR).is_ok();
    if task.is_none() && entry.is_none() && !dir {
        return Err(refused("It is not installed.".into()));
    }
    // Held open, so that the names below mean our files in our folder.
    let folder = if dir {
        Some(open_dir().map_err(refused)?.0)
    } else {
        None
    };

    close(copies()).map_err(failed)?;
    let steps = || -> Done {
        // Again, as a copy may have switched it on until it was closed.
        taskmgr::set(false)?;
        // Without the program, nothing could take these back.
        let left: Vec<_> = block::remove_all()
            .into_iter()
            .filter_map(|(what, result)| Some(format!("{what}: {}", result.err()?)))
            .collect();
        if !left.is_empty() {
            return Err(format!(
                "These apps are still disabled or blocked:\n{}",
                left.join("\n")
            ));
        }
        task::remove()
            .map_err(|e| format!("The scheduled task could not be removed. {}", plain(e)))?;
        remove(programs_dir()?.join(LINK))?;
        for file in [NEW, OLD, RESTORE] {
            remove(file)?;
        }
        if !installed() {
            for_5_s(|| remove(EXE))?;
        }
        reg::delete_key(Root::Machine, ENTRY).map_err(|e| {
            format!(
                "The entry in Installed apps could not be removed. {}",
                plain(e)
            )
        })
    };
    steps().map_err(failed)?;
    drop(folder);
    if !installed() {
        let _ = fs::remove_dir(DIR); // stays if someone else has put a file there
    }
    Ok(one)
}

/// A running program cannot delete its own file, so `cmd` does it once we are gone: exactly this
/// file, then the folder if it is empty. Not at the next restart, when it would hit a new
/// installation. `/d`: no commands that the user's registry has for every `cmd`.
fn delete_after_us(dir: &str, exe: &str) -> Done {
    let system = system_dir().ok_or("Windows did not say where it is.")?;
    let ping = system.join("PING.EXE");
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
        return Err("A running copy of Task Control does not close. End it and try again.".into());
    }
    Ok(())
}

/// Waits for a running copy and asks it for its window.
fn show_window(seconds: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !single::signal(SHOW_EVENT) {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

// ----- Helpers -----

/// Already gone is fine. Deletes a link itself, never what it points to.
fn remove(path: impl AsRef<Path>) -> Done {
    match fs::remove_file(&path) {
        Err(e) if !matches!(e.kind(), ErrorKind::NotFound) => Err(format!(
            "{} could not be deleted. {e}",
            path.as_ref().display()
        )),
        _ => Ok(()),
    }
}

fn replace(from: &str, to: &str) -> Done {
    let (a, b) = (wide(from), wide(to));
    for_5_s(|| {
        let how = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
        // SAFETY: both names end with NUL.
        unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), how) }
            .map_err(|e| format!("{to} could not be replaced. {}", plain(e)))
    })
}

/// A virus scanner, or a program that has just ended, may hold a file for a moment.
fn for_5_s(mut f: impl FnMut() -> Done) -> Done {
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
    let sd = Sd::parse("D:P(A;;GA;;;BA)(A;;GA;;;SY)").ok_or("Windows refused our rights.")?;
    let mut sa = sd.attributes();
    sa.bInheritHandle = true.into();
    // SAFETY: `sa` points into `sd`, which outlives the call. The handle is closed once.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let made = CreateMutexW(Some(&sa), false, PCWSTR(name.as_ptr())).map(|h| Owned::new(h));
        match made {
            Ok(h) if GetLastError() != ERROR_ALREADY_EXISTS => Ok(h),
            _ => Err("Task Control is being installed or removed already.".into()),
        }
    }
}

/// The user of this process is the one who is signed in here. With the password of another
/// administrator, the task would be for that account and never start.
fn session_is_ours() -> bool {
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
        format!("Error {:#x}.", e.code().0)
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
