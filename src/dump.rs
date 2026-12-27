//! Full memory dumps of one process, one at a time for the whole program.
// The caller is the process menu, which comes with `control.rs`.
#![cfg_attr(not(test), allow(dead_code))]

use std::ffi::c_void;
use std::fs;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use windows::core::{s, w, BOOL, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, STILL_ACTIVE};
use windows::Win32::Storage::FileSystem::{GetFileSizeEx, MoveFileW};
use windows::Win32::System::Diagnostics::Debug::{
    CancelCallback, MiniDumpWithFullMemory, MiniDumpWithFullMemoryInfo, MiniDumpWithThreadInfo,
    MiniDumpWithUnloadedModules, MINIDUMP_CALLBACK_INFORMATION, MINIDUMP_CALLBACK_INPUT,
    MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE,
    MINIDUMP_USER_STREAM_INFORMATION,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetExitCodeProcess;

const GIB: u64 = 1 << 30;

/// The dump that is being saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub pid: u32,
    pub written: u64,
    pub expected: u64,
}

static NOW: Mutex<Option<Status>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn running() -> MutexGuard<'static, Option<Status>> {
    NOW.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn now() -> Option<Status> {
    *running()
}

/// Stops the dump that is being saved; its file is deleted.
pub fn cancel() {
    let now = running();
    if now.is_some() {
        CANCEL.store(true, Ordering::SeqCst);
    }
}

/// Holds the one place for a dump until it is dropped.
struct Claim;

impl Claim {
    fn take(status: Status) -> Result<Claim, String> {
        let mut now = running();
        if now.is_some() {
            return Err("A memory dump is already being saved".into());
        }
        CANCEL.store(false, Ordering::SeqCst);
        *now = Some(status);
        Ok(Claim)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        *running() = None;
    }
}

/// Deletes the unfinished file unless it was renamed.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The size a dump of `process` is likely to have. It needs `PROCESS_QUERY_INFORMATION` and
/// `PROCESS_VM_READ`.
pub(crate) fn expected(process: HANDLE) -> Result<u64, String> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the size says that the longer structure is meant.
    unsafe {
        let to =
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>();
        GetProcessMemoryInfo(process, to, size).map_err(|e| e.message())?;
    }
    let private = counters.PrivateUsage as u64;
    Ok(private + private / 4)
}

/// Whether a disk with `free` bytes has room for a dump of `expected` bytes and 1 GiB beside it.
fn room(expected: u64, free: Option<u64>) -> Result<(), String> {
    match free {
        Some(free) if free >= expected.saturating_add(GIB) => Ok(()),
        Some(free) => Err(format!(
            "Not enough free space: about {:.1} GB and 1 GB to spare are needed, {:.1} GB are free",
            expected as f64 / GIB as f64,
            free as f64 / GIB as f64
        )),
        None => Err("Windows does not say how much space is free".into()),
    }
}

/// `<name>-<pid>-<date-time>.dmp`, with nothing in it that leads out of the folder.
fn file_name(name: &str, pid: u32, time: &str) -> String {
    let clean: String = name
        .chars()
        .take(60)
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    format!("{clean}-{pid}-{time}.dmp")
}

/// Unfinished files that an earlier dump left, for example at a power cut.
fn remove_old_parts(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().ends_with(".dmp.part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

type Write = unsafe extern "system" fn(
    HANDLE,
    u32,
    HANDLE,
    MINIDUMP_TYPE,
    *const MINIDUMP_EXCEPTION_INFORMATION,
    *const MINIDUMP_USER_STREAM_INFORMATION,
    *const MINIDUMP_CALLBACK_INFORMATION,
) -> BOOL;

/// Loaded on first use, from the system folder only.
fn writer() -> Result<Write, String> {
    let failed = || "Windows' dump library did not load".to_string();
    // SAFETY: the type is that of the function.
    unsafe {
        let dll = LoadLibraryExW(w!("dbghelp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|_| failed())?;
        let f = GetProcAddress(dll, s!("MiniDumpWriteDump")).ok_or_else(failed)?;
        Ok(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            Write,
        >(f))
    }
}

/// Asked by `MiniDumpWriteDump` while it writes. `param` is the file.
unsafe extern "system" fn progress(
    param: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> BOOL {
    // SAFETY: Windows gives valid pointers; the structures are packed, so nothing is referenced.
    unsafe {
        if (*input).CallbackType == CancelCallback.0 as u32 {
            let mut size = 0i64;
            if GetFileSizeEx(HANDLE(param), &mut size).is_ok() {
                if let Some(now) = running().as_mut() {
                    now.written = size as u64;
                }
            }
            (*output).Anonymous.Anonymous2.CheckCancel = true.into();
            (*output).Anonymous.Anonymous2.Cancel = CANCEL.load(Ordering::SeqCst).into();
        }
    }
    true.into()
}

fn ended(process: HANDLE) -> bool {
    let mut code = 0;
    // SAFETY: `code` outlives the call.
    unsafe { GetExitCodeProcess(process, &mut code) }.is_ok() && code != STILL_ACTIVE.0 as u32
}

/// Saves the memory of `process` below `dir`, which must be a folder that only administrators can
/// write to, and returns the file. The process stands still meanwhile. It needs
/// `PROCESS_QUERY_INFORMATION` and `PROCESS_VM_READ`. A dump that fails leaves no file.
pub(crate) fn write(process: HANDLE, pid: u32, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let expected = expected(process)?;
    let _claim = Claim::take(Status {
        pid,
        written: 0,
        expected,
    })?;
    let folder = dir.join("dumps");
    // Not `create_dir_all`: a data folder that is gone must not be made again with open rights.
    if let Err(e) = fs::create_dir(&folder) {
        if !folder.is_dir() {
            return Err(format!("Could not make the dumps folder: {e}"));
        }
    }
    remove_old_parts(&folder);
    room(expected, crate::db::free_bytes(&folder))?;
    let write = writer()?;

    // SAFETY: plain call.
    let t = unsafe { GetLocalTime() };
    let time = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let done = folder.join(file_name(name, pid, &time));
    let part = done.with_extension("dmp.part");
    let file = fs::File::create_new(&part).map_err(|e| format!("Could not make the file: {e}"))?;
    let part = Part(part);
    let handle = HANDLE(file.as_raw_handle());
    let callback = MINIDUMP_CALLBACK_INFORMATION {
        CallbackRoutine: Some(progress),
        CallbackParam: handle.0,
    };
    let kind = MINIDUMP_TYPE(
        MiniDumpWithFullMemory.0
            | MiniDumpWithFullMemoryInfo.0
            | MiniDumpWithThreadInfo.0
            | MiniDumpWithUnloadedModules.0,
    );
    // SAFETY: the file and the callback's record outlive the call.
    let written = unsafe {
        let none = std::ptr::null();
        write(
            process,
            pid,
            handle,
            kind,
            none,
            std::ptr::null(),
            &callback,
        )
        .as_bool()
    };
    // Read at once, before another call replaces it.
    let error = windows::core::Error::from_thread();
    let flushed = file.sync_all();
    drop(file);
    // Each of these also after a reported success: the file could be cut short.
    if CANCEL.load(Ordering::SeqCst) || error.code() == cancelled() && !written {
        return Err("Cancelled".into());
    }
    if ended(process) {
        return Err("The program ended while it was being saved".into());
    }
    if !written {
        // `MiniDumpWriteDump` leaves an HRESULT, not a Win32 error, as the last error.
        return Err(format!("Could not save it: {}", error.message()));
    }
    flushed.map_err(|e| format!("Could not save it: {e}"))?;
    // Never over a file that is there.
    // SAFETY: both texts end in NUL.
    unsafe {
        MoveFileW(
            PCWSTR(HSTRING::from(part.0.as_os_str()).as_ptr()),
            PCWSTR(HSTRING::from(done.as_os_str()).as_ptr()),
        )
    }
    .map_err(|e| format!("Could not save it: {}", e.message()))?;
    Ok(done)
}

fn cancelled() -> HRESULT {
    ERROR_CANCELLED.to_hresult()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::test_dir;
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    use windows::Win32::System::Threading::{TerminateProcess, CREATE_NO_WINDOW};

    static ONE: Mutex<()> = Mutex::new(());

    fn one() -> MutexGuard<'static, ()> {
        ONE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Not a test of its own: the program that is dumped. It holds `TC_DUMP_MB` of memory until
    /// its input is closed.
    #[test]
    #[ignore = "started by other tests"]
    fn child() {
        let Ok(mb) = std::env::var("TC_DUMP_MB") else {
            return;
        };
        let held = vec![7u8; mb.parse::<usize>().unwrap() << 20];
        fs::write(std::env::var("TC_DUMP_READY").unwrap(), "").unwrap();
        let _ = std::io::stdin().read(&mut [0]);
        std::hint::black_box(held);
    }

    /// A copy of this test program that holds `mb` MiB. It ends with this value.
    struct Target(Child);

    impl Target {
        fn new(dir: &Path, mb: usize) -> Target {
            let ready = dir.join("ready");
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "dump::tests::child", "--ignored"])
                .env("TC_DUMP_MB", mb.to_string())
                .env("TC_DUMP_READY", &ready)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0)
                .spawn()
                .unwrap();
            let target = Target(child);
            let begun = Instant::now();
            while !ready.exists() {
                assert!(begun.elapsed() < Duration::from_secs(30), "child not ready");
                std::thread::sleep(Duration::from_millis(10));
            }
            target
        }

        fn process(&self) -> HANDLE {
            HANDLE(self.0.as_raw_handle())
        }

        fn dump(&self, dir: &Path) -> Result<PathBuf, String> {
            write(self.process(), self.0.id(), dir, "tc test")
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir.join("dumps"))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// Runs `act` once the dump of `target` has written something, and returns the dump's answer
    /// and the time from `act` to it.
    fn during(
        target: &Target,
        dir: &Path,
        act: impl FnOnce() + Send,
    ) -> (Result<PathBuf, String>, Duration) {
        std::thread::scope(|scope| {
            let acted = scope.spawn(move || {
                let begun = Instant::now();
                while !now().is_some_and(|s| s.written > 1 << 20) {
                    assert!(begun.elapsed() < Duration::from_secs(30), "nothing written");
                    std::thread::yield_now();
                }
                act();
                Instant::now()
            });
            let answer = target.dump(dir);
            let at = acted.join().unwrap();
            (answer, at.elapsed())
        })
    }

    #[test]
    fn space_and_names() {
        assert!(room(GIB, Some(2 * GIB)).is_ok());
        assert!(room(GIB, Some(2 * GIB - 1)).is_err());
        assert!(room(u64::MAX, Some(u64::MAX - 1)).is_err());
        assert!(room(0, None).is_err());
        assert_eq!(
            file_name(r"..\..\a/b:c?.exe", 7, "t"),
            ".._.._a_b_c_.exe-7-t.dmp"
        );
        assert!(file_name(&"x".repeat(500), 7, "t").len() < 80);
    }

    #[test]
    fn a_dump_is_whole_and_old_parts_go() {
        let _one = one();
        let dir = test_dir("dump whole");
        fs::create_dir(dir.join("dumps")).unwrap();
        fs::write(dir.join("dumps").join("old-1-t.dmp.part"), "half").unwrap();
        let target = Target::new(&dir, 64);
        let expected = expected(target.process()).unwrap();
        let file = target.dump(&dir).unwrap();
        assert!(file.starts_with(dir.join("dumps")));
        assert_eq!(files(&dir).len(), 1, "{:?}", files(&dir));
        let mut head = [0; 4];
        fs::File::open(&file)
            .unwrap()
            .read_exact(&mut head)
            .unwrap();
        assert_eq!(&head, b"MDMP");
        let size = fs::metadata(&file).unwrap().len();
        assert!(
            size > 64 << 20 && size < expected + (128 << 20),
            "{size} {expected}"
        );
        assert_eq!(now(), None);
        drop(target);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cancelled_dump_leaves_no_file_and_only_one_runs() {
        let _one = one();
        let dir = test_dir("dump cancel");
        let target = Target::new(&dir, 512);
        let (answer, took) = during(&target, &dir, || {
            let second = target.dump(&dir).unwrap_err();
            assert_eq!(second, "A memory dump is already being saved");
            cancel();
        });
        assert_eq!(answer.unwrap_err(), "Cancelled");
        eprintln!("cancel took {took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
        assert_eq!(files(&dir), Vec::<String>::new());
        assert_eq!(now(), None);
        drop(target);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_program_that_ends_meanwhile_leaves_no_file() {
        let _one = one();
        let dir = test_dir("dump killed");
        let target = Target::new(&dir, 512);
        let process = target.process().0 as usize;
        // At once: a program started to do it would be slower than the dump.
        let (answer, _) = during(&target, &dir, move || {
            // SAFETY: the handle of our own child, which outlives this call.
            unsafe { TerminateProcess(HANDLE(process as *mut c_void), 1) }.unwrap();
        });
        assert!(answer.is_err(), "{answer:?}");
        assert_eq!(files(&dir), Vec::<String>::new(), "{answer:?}");
        drop(target);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_that_is_gone_is_not_made() {
        let _one = one();
        let dir = test_dir("dump gone");
        let target = Target::new(&dir, 1);
        let gone = dir.join("not there");
        assert!(target.dump(&gone).is_err());
        assert!(!gone.exists());
        drop(target);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The folder rights that the program gives its data folder reach the file.
    #[test]
    #[ignore = "needs admin"]
    fn admin_the_file_is_for_administrators_only() {
        use crate::single::{describe_handle, private_folder, Who};
        use windows::Win32::Security::Authorization::SE_FILE_OBJECT;
        assert!(crate::single::is_elevated());
        let _one = one();
        let dir = std::env::temp_dir().join(format!("tc dump admin {}", std::process::id()));
        let held = private_folder(&dir)
            .map_err(|_| "no private folder")
            .unwrap();
        let scratch = test_dir("dump admin ready");
        let target = Target::new(&scratch, 1);
        let file = target.dump(&dir).unwrap();
        let open = fs::File::open(&file).unwrap();
        let rights = describe_handle(HANDLE(open.as_raw_handle()), SE_FILE_OBJECT).unwrap();
        assert!(matches!(rights.owner, Who::Admins), "owner");
        assert!(rights
            .rules
            .unwrap()
            .iter()
            .all(|(_, _, who)| matches!(who, Who::Admins | Who::System)));
        drop((open, held, target));
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&scratch).unwrap();
    }

    /// The plan's proof: on 2 GiB the cancel works within a second.
    #[test]
    #[ignore = "writes a large file"]
    fn pc_cancel_stops_a_large_dump() {
        let _one = one();
        let dir = test_dir("dump large");
        let target = Target::new(&dir, 2048);
        let (answer, took) = during(&target, &dir, cancel);
        eprintln!("cancel took {took:?}");
        assert_eq!(answer.unwrap_err(), "Cancelled");
        assert!(took < Duration::from_secs(1), "{took:?}");
        assert_eq!(files(&dir), Vec::<String>::new());
        drop(target);
        fs::remove_dir_all(&dir).unwrap();
    }
}
