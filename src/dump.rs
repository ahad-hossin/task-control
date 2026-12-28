//! Full memory dumps of one process, one at a time for the whole program.

use std::ffi::c_void;
use std::fs;
use std::io::{ErrorKind, PipeWriter, Read, Write as _};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows::core::{s, w, Error, Owned, BOOL, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_CANCELLED, E_INVALIDARG, FILETIME, GENERIC_WRITE,
    HANDLE, S_FALSE, S_OK, UNICODE_STRING, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileType, MoveFileW, SetFileInformationByHandle, DELETE,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_TYPE_DISK,
};
use windows::Win32::System::Diagnostics::Debug::{
    CancelCallback, IoFinishCallback, IoStartCallback, IoWriteAllCallback, MiniDumpWithFullMemory,
    MiniDumpWithFullMemoryInfo, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
    MiniDumpWithoutAuxiliaryState, ModuleCallback, MINIDUMP_CALLBACK_INFORMATION,
    MINIDUMP_CALLBACK_INPUT, MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_CALLBACK_TYPE,
    MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MINIDUMP_USER_STREAM_INFORMATION,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, GetProcessId, GetProcessTimes, WaitForSingleObject,
    CREATE_NO_WINDOW, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
    STARTF_FORCEOFFFEEDBACK, STARTF_USESTDHANDLES, STARTUPINFOW,
};

use crate::lang;
use crate::place;
use crate::single::{join_args, wide};
use crate::ui::fmt;

const GIB: u64 = 1 << 30;
const POLL: Duration = Duration::from_millis(20);
/// The argument for the process that writes the dump.
pub(crate) const CHILD: &str = "--write-dump";

/// A finished dump.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    pub file: PathBuf,
    /// It is a .NET program, and the data that helps to read its objects is not in the file. All
    /// of its memory is.
    pub without_dotnet: bool,
}

/// The dump that is being saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub pid: u32,
    pub written: u64,
    pub expected: u64,
}

static NOW: Mutex<Option<Status>> = Mutex::new(None);
/// Set by `cancel`, and in the process that writes when our program cancels or is gone.
static CANCEL: AtomicBool = AtomicBool::new(false);

fn running() -> MutexGuard<'static, Option<Status>> {
    NOW.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn now() -> Option<Status> {
    *running()
}

/// For pictures: what `now` says, without a dump.
#[cfg(test)]
pub fn pretend(status: Option<Status>) {
    *running() = status;
}

/// Stops the dump that is being saved; its file is deleted.
pub fn cancel() {
    let now = running();
    if now.is_some() {
        CANCEL.store(true, Ordering::SeqCst);
    }
}

/// For the end of the program: cancels, and waits up to 3 seconds for the file to be gone.
pub fn stop() {
    cancel();
    let begun = Instant::now();
    while now().is_some() && begun.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(POLL);
    }
}

pub(crate) const MOVING: &str =
    n!("The data is being moved to another folder. Try again when that is done.");

/// Holds the one place for a dump until it is dropped.
struct Claim;

impl Claim {
    fn take(status: Status) -> Result<Claim, String> {
        let mut now = running();
        if now.is_some() {
            return Err(t!("A memory dump is already being saved").into());
        }
        if place::now().is_some() {
            return Err(lang::get(MOVING).into());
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
        // An antivirus program may hold it for a moment. After that, the next start deletes it.
        for _ in 0..100 {
            match fs::remove_file(&self.0) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => return,
            }
        }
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
        Some(free) => Err(tf!(
            "Not enough free space: about {needed} GB and 1 GB to spare are needed, {free} GB are free",
            needed = fmt::decimal(expected as f64 / GIB as f64, 1),
            free = fmt::decimal(free as f64 / GIB as f64, 1)
        )),
        None => Err(t!("Windows does not say how much space is free").into()),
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

/// Deletes unfinished files below the data folder `dir` that an earlier dump left, for example at
/// a power cut. They can hold passwords.
pub(crate) fn remove_old_parts(dir: &Path) {
    for entry in fs::read_dir(dir.join("dumps"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.file_name().to_string_lossy().ends_with(".dmp.part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The dumps that this run has saved: the only ones that `delete_saved` takes.
static SAVED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

const DELETE_IN_USE: &str =
    n!("Another program is using it, so it was not deleted. Close that program and try again.");

/// A dump of the data folder `dir` by its form: directly in `dumps`, ending in .dmp, and neither
/// it nor that folder a link.
fn is_dump(dir: &Path, file: &Path) -> bool {
    let folder = dir.join("dumps");
    let plain = |p: &Path| {
        let meta = fs::symlink_metadata(p).ok()?;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0).then_some(meta)
    };
    file.parent() == Some(folder.as_path())
        && file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("dmp"))
        && plain(&folder).is_some_and(|m| m.is_dir())
        && plain(file).is_some_and(|m| m.is_file())
}

fn delete(dir: &Path, file: &Path) -> std::result::Result<(), String> {
    // It would be there again afterwards.
    if place::now().is_some() {
        return Err(lang::get(MOVING).into());
    }
    if matches!(fs::symlink_metadata(file), Err(e) if e.kind() == ErrorKind::NotFound) {
        return Err(t!("It is not there any more").into());
    }
    if !is_dump(dir, file) {
        return Err(t!("This is not a memory dump of Task Control").into());
    }
    fs::remove_file(file).map_err(|e| match e.raw_os_error() {
        // In use, or mapped into a program that reads it.
        Some(5 | 32) => lang::get(DELETE_IN_USE).into(),
        _ => tf!("It could not be deleted: {why}", why = e),
    })
}

/// Deletes a dump that this run has saved into the data folder `dir`, and no other file.
pub(crate) fn delete_saved(dir: &Path, file: &Path) -> std::result::Result<(), String> {
    let saved = SAVED.lock().unwrap_or_else(PoisonError::into_inner);
    if !saved.iter().any(|f| f == file) {
        return Err(t!("Task Control has not saved this file since it started").into());
    }
    delete(dir, file)
}

fn all(dir: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let entries = fs::read_dir(dir.join("dumps")).into_iter().flatten();
    entries
        .flatten()
        .map(|e| e.path())
        .filter(move |p| is_dump(dir, p))
}

/// How many dumps the data folder `dir` holds, and their bytes.
pub(crate) fn stored(dir: &Path) -> (u32, u64) {
    let size = |p: PathBuf| fs::metadata(p).map_or(0, |m| m.len());
    all(dir).fold((0, 0), |(n, bytes), p| (n + 1, bytes + size(p)))
}

/// Deletes every dump of the data folder `dir`. The result in words.
pub(crate) fn delete_all(dir: &Path) -> String {
    let (mut done, mut left, mut why) = (0, 0, String::new());
    for file in all(dir).collect::<Vec<_>>() {
        match delete(dir, &file) {
            Ok(()) => done += 1,
            Err(e) => (left, why) = (left + 1, e),
        }
    }
    let deleted = tn!(n = done, "Deleted {n} file.", "Deleted {n} files.");
    match left {
        0 => deleted,
        _ => {
            let left = tn!(n = left, "{n} file left.", "{n} files left.");
            format!("{deleted} {left} {why}")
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
fn writer() -> Option<Write> {
    // SAFETY: the type is that of the function.
    unsafe {
        let dll = LoadLibraryExW(w!("dbghelp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let f = GetProcAddress(dll, s!("MiniDumpWriteDump"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            Write,
        >(f))
    }
}

/// The program that is saved runs .NET.
// shortcut: not seen in a program with .NET inside its own file, whose modules do not tell.
static RUNTIME: AtomicBool = AtomicBool::new(false);
/// The library of .NET that adds the data about its objects was loaded. Windows goes on without
/// saying so if it cannot be.
static HELPER: AtomicBool = AtomicBool::new(false);

/// Sets `HELPER` from now on.
fn note_dotnet() {
    /// `LDR_DLL_LOADED_NOTIFICATION_DATA`
    #[repr(C)]
    struct Library {
        flags: u32,
        path: *const UNICODE_STRING,
        name: *const UNICODE_STRING,
        base: *const c_void,
        size: u32,
    }
    type Told = unsafe extern "system" fn(u32, *const Library, *const c_void);
    #[link(name = "ntdll", kind = "raw-dylib")]
    extern "system" {
        fn LdrRegisterDllNotification(
            flags: u32,
            told: Told,
            context: *const c_void,
            cookie: *mut *const c_void,
        ) -> i32;
    }
    unsafe extern "system" fn told(what: u32, library: *const Library, _: *const c_void) {
        // SAFETY: Windows gives valid pointers; the length is in bytes.
        let name = unsafe {
            let name = &*(*library).name;
            std::slice::from_raw_parts(name.Buffer.0, usize::from(name.Length) / 2)
        };
        let name = String::from_utf16_lossy(name).to_ascii_lowercase();
        // `mscordaccore.dll` and, in the .NET that is part of Windows, `mscordacwks.dll`.
        if what == 1 && name.starts_with("mscordac") {
            HELPER.store(true, Ordering::SeqCst);
        }
    }
    let mut cookie = null();
    // SAFETY: the types are those of the function, and `told` lives as long as the process.
    unsafe { LdrRegisterDllNotification(0, told, null(), &mut cookie) };
}

/// Asked by `MiniDumpWriteDump`, which leaves the writing to it: Windows itself asks about a cancel
/// only before each block of memory, and one can have many GB. A cancel lets the program that is
/// saved go on; ending this process would leave it standing still for good. `file` is a `File`.
#[allow(non_upper_case_globals)] // names of Windows
unsafe extern "system" fn progress(
    file: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> BOOL {
    let cancelled = CANCEL.load(Ordering::SeqCst);
    // SAFETY: Windows gives valid pointers; the structures are packed, so nothing is referenced.
    unsafe {
        let status = &raw mut (*output).Anonymous.Status;
        match MINIDUMP_CALLBACK_TYPE((*input).CallbackType as i32) {
            CancelCallback => {
                (*output).Anonymous.Anonymous2.CheckCancel = true.into();
                (*output).Anonymous.Anonymous2.Cancel = cancelled.into();
            }
            IoStartCallback => status.write_unaligned(S_FALSE), // we write
            IoWriteAllCallback if cancelled => {
                status.write_unaligned(ERROR_CANCELLED.to_hresult());
            }
            IoWriteAllCallback => {
                let io = (*input).Anonymous.Io;
                let bytes = std::slice::from_raw_parts(io.Buffer.cast(), io.BufferBytes as usize);
                let done = write_at(&*file.cast(), bytes, io.Offset);
                status.write_unaligned(done.map_or_else(|e| Error::from(e).code(), |()| S_OK));
            }
            IoFinishCallback => status.write_unaligned(S_OK),
            ModuleCallback => {
                let path = (*input).Anonymous.Module.FullPath;
                let path = String::from_utf16_lossy(path.as_wide()).to_ascii_lowercase();
                let name = path.rsplit('\\').next().unwrap_or_default();
                if ["coreclr.dll", "clr.dll", "mscorwks.dll"].contains(&name) {
                    RUNTIME.store(true, Ordering::SeqCst);
                }
            }
            _ => {}
        }
    }
    true.into()
}

fn write_at(file: &fs::File, mut bytes: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let n = file.seek_write(bytes, offset)?;
        bytes = &bytes[n..];
        offset += n as u64;
    }
    Ok(())
}

fn ended(process: HANDLE) -> bool {
    let mut times = [FILETIME::default(); 4];
    let [made, exit, kernel, user] = &mut times;
    // SAFETY: the times outlive the call. The exit code would not do: 259 also means "running".
    unsafe { GetProcessTimes(process, made, exit, kernel, user) }.is_ok()
        && *exit != FILETIME::default()
}

/// Starts our own program to write the dump of `process` into `file`: for a .NET program Windows
/// loads a library from that program's folder into the process that writes. That one gets
/// libraries of Microsoft only, and it inherits nothing but these two handles and a pipe. Closing
/// the pipe cancels it, which also happens when this process ends in any way.
fn start_writer(
    process: HANDLE,
    file: &fs::File,
) -> windows::core::Result<(Owned<HANDLE>, PipeWriter)> {
    // PROCESS_CREATION_MITIGATION_POLICY_BLOCK_NON_MICROSOFT_BINARIES_ALWAYS_ON
    let microsoft_only: u64 = 1 << 44;
    let exe = wide(std::env::current_exe()?);
    let (theirs, mut ours) = std::io::pipe()?;
    let given = [
        inheritable(HANDLE(theirs.as_raw_handle()))?,
        inheritable(process)?,
        inheritable(HANDLE(file.as_raw_handle()))?,
    ];
    let handles = given.each_ref().map(|h| **h);
    let startup = STARTUPINFOW {
        dwFlags: STARTF_USESTDHANDLES | STARTF_FORCEOFFFEEDBACK,
        hStdInput: handles[0],
        ..Default::default()
    };
    let attributes = [
        (
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            handles.as_ptr().cast(),
            size_of_val(&handles),
        ),
        (
            PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
            (&raw const microsoft_only).cast(),
            size_of_val(&microsoft_only),
        ),
    ];
    #[cfg(not(test))]
    let args = [CHILD];
    #[cfg(test)]
    let args = tests::WRITER;
    let name = std::iter::once("taskcontrol");
    let mut line = join_args(name.chain(args).map(Into::into));
    // SAFETY: the attributes and the texts outlive the call; the handles are new and ours.
    let child = unsafe {
        let made = crate::launch::create_with(
            None,
            &attributes,
            startup,
            PCWSTR(exe.as_ptr()),
            &mut line,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
        )?;
        drop(Owned::new(made.hThread));
        Owned::new(made.hProcess)
    };
    // Inherited handles keep their numbers.
    for handle in &handles[1..] {
        ours.write_all(&(handle.0 as u64).to_le_bytes())?;
    }
    Ok((child, ours))
}

fn inheritable(handle: HANDLE) -> windows::core::Result<Owned<HANDLE>> {
    let mut copy = HANDLE::default();
    // SAFETY: `copy` outlives the call and is new and ours after it.
    unsafe {
        let own = GetCurrentProcess();
        DuplicateHandle(own, handle, own, &mut copy, 0, true, DUPLICATE_SAME_ACCESS)?;
        Ok(Owned::new(copy))
    }
}

/// The process that `start_writer` starts. Returns its exit code: 0 for a whole dump, 1 for one
/// without the data for .NET, or the `HRESULT` of the failure. Without its handles it does nothing.
pub(crate) fn write_child() -> i32 {
    let mut numbers = [[0u8; 8]; 2];
    let mut pipe = std::io::stdin();
    if pipe.read_exact(numbers.as_flattened_mut()).is_err() {
        return E_INVALIDARG.0;
    }
    let [process, file] = numbers.map(|n| HANDLE(u64::from_le_bytes(n) as *mut c_void));
    // SAFETY: plain calls; a number that is no handle of the right kind fails.
    if unsafe { GetProcessId(process) == 0 || GetFileType(file) != FILE_TYPE_DISK } {
        return E_INVALIDARG.0;
    }
    // SAFETY: the handle is open, was given to this process, and nothing else here closes it.
    let file = unsafe { fs::File::from_raw_handle(file.0) };
    std::thread::spawn(move || {
        let _ = pipe.read(&mut [0]);
        CANCEL.store(true, Ordering::SeqCst);
    });
    note_dotnet();
    let error = match write_to(process, &file, MINIDUMP_TYPE(0)) {
        // Cancelled only now, perhaps by the end of our program: then nobody will rename the file.
        Ok(()) if CANCEL.load(Ordering::SeqCst) => ERROR_CANCELLED.to_hresult(),
        Ok(()) => {
            return i32::from(RUNTIME.load(Ordering::SeqCst) && !HELPER.load(Ordering::SeqCst))
        }
        Err(e) => e,
    };
    if RUNTIME.load(Ordering::SeqCst)
        && !CANCEL.load(Ordering::SeqCst)
        && !ended(process)
        && file.set_len(0).is_ok()
        && write_to(process, &file, MiniDumpWithoutAuxiliaryState).is_ok()
    {
        return 1;
    }
    // Our program does it too, unless it is gone.
    let gone = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the size is that of the structure.
    let _ = unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const gone).cast(),
            size_of_val(&gone) as u32,
        )
    };
    error.0
}

fn write_to(process: HANDLE, file: &fs::File, also: MINIDUMP_TYPE) -> Result<(), HRESULT> {
    let write = writer().ok_or(Error::from_thread().code())?;
    let callback = MINIDUMP_CALLBACK_INFORMATION {
        CallbackRoutine: Some(progress),
        CallbackParam: (file as *const fs::File as *mut fs::File).cast(),
    };
    let kind = MINIDUMP_TYPE(
        MiniDumpWithFullMemory.0
            | MiniDumpWithFullMemoryInfo.0
            | MiniDumpWithThreadInfo.0
            | MiniDumpWithUnloadedModules.0
            | also.0,
    );
    let file = HANDLE(file.as_raw_handle());
    // SAFETY: the file and the callback's record outlive the call.
    unsafe {
        let pid = GetProcessId(process);
        if write(process, pid, file, kind, null(), null(), &callback).as_bool() {
            return Ok(());
        }
    }
    // `MiniDumpWriteDump` leaves an HRESULT, not a Win32 error, as the last error.
    Err(Error::from_thread().code())
}

/// Saves the memory of `process` below `dir`, which must be a folder that only administrators can
/// write to, and returns the file. The process stands still meanwhile. It needs
/// `PROCESS_QUERY_INFORMATION` and `PROCESS_VM_READ`. A dump that fails leaves no file.
pub(crate) fn write(process: HANDLE, pid: u32, dir: &Path, name: &str) -> Result<Saved, String> {
    write_while(process, pid, dir, name, crate::db::free_bytes)
}

/// `free` says how much space the disk of a folder has.
fn write_while(
    process: HANDLE,
    pid: u32,
    dir: &Path,
    name: &str,
    free: impl Fn(&Path) -> Option<u64>,
) -> Result<Saved, String> {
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
            return Err(tf!("Could not make the dumps folder: {why}", why = e));
        }
    }
    remove_old_parts(dir);
    room(expected, free(&folder))?;

    // SAFETY: plain call.
    let t = unsafe { GetLocalTime() };
    let time = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let done = folder.join(file_name(name, pid, &time));
    let part = done.with_extension("dmp.part");
    let file = fs::File::options()
        .write(true)
        .access_mode(GENERIC_WRITE.0 | DELETE.0)
        .create_new(true)
        .open(&part)
        .map_err(|e| tf!("Could not make the file: {why}", why = e))?;
    let part = Part(part);
    let failed = |why: &dyn std::fmt::Display| tf!("Could not save it: {why}", why = why);
    let (child, pipe) = start_writer(process, &file).map_err(|e| failed(&e.message()))?;
    let (mut pipe, mut full, mut code) = (Some(pipe), false, 0);
    // SAFETY: the handle is open.
    while unsafe { WaitForSingleObject(*child, POLL.as_millis() as u32) } == WAIT_TIMEOUT {
        if let (Ok(so_far), Some(now)) = (file.metadata(), running().as_mut()) {
            now.written = so_far.len();
        }
        // The size is a guess: mapped files are saved too.
        full |= free(&folder).is_some_and(|free| free < GIB);
        if full || CANCEL.load(Ordering::SeqCst) {
            pipe = None;
        }
    }
    // SAFETY: `code` outlives the call.
    unsafe { GetExitCodeProcess(*child, &mut code) }.map_err(|e| failed(&e.message()))?;
    // Writing a file to the disk that is deleted next would only take time.
    let flushed = match pipe {
        Some(_) if code <= 1 => file.sync_all(),
        _ => Ok(()),
    };
    drop((file, pipe));
    // Each of these also after a reported success: the file could be cut short.
    if CANCEL.load(Ordering::SeqCst) {
        // `ui::actions` knows it by this and shows nothing.
        return Err("Cancelled".into()); // lang: no
    }
    if full {
        return Err(t!("Not enough free space").into());
    }
    if ended(process) {
        return Err(t!("The program ended while it was being saved").into());
    }
    if code > 1 {
        let error = Error::from_hresult(HRESULT(code as i32));
        return Err(match error.message() {
            text if text.is_empty() => failed(&error.code()),
            text => failed(&text),
        });
    }
    flushed.map_err(|e| failed(&e))?;
    // Never over a file that is there.
    // SAFETY: both texts end in NUL.
    unsafe {
        MoveFileW(
            PCWSTR(HSTRING::from(part.0.as_os_str()).as_ptr()),
            PCWSTR(HSTRING::from(done.as_os_str()).as_ptr()),
        )
    }
    .map_err(|e| failed(&e.message()))?;
    let mut saved = SAVED.lock().unwrap_or_else(PoisonError::into_inner);
    saved.push(done.clone());
    Ok(Saved {
        file: done,
        without_dotnet: code == 1,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::recorder::test_dir;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use windows::Win32::System::Threading::{
        GetProcessMitigationPolicy, OpenProcess, ProcessSignaturePolicy, TerminateProcess,
        PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };

    /// The arguments by which this test program becomes the process that writes.
    pub(super) const WRITER: [&str; 3] = ["--exact", "dump::tests::writing_child", "--ignored"];

    #[test]
    #[ignore = "started by other tests"]
    fn writing_child() {
        std::process::exit(write_child());
    }

    pub(crate) static ONE: Mutex<()> = Mutex::new(());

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
        let library = std::env::var("TC_DUMP_LOAD").map(HSTRING::from);
        // SAFETY: a library of Windows under another name.
        let _library =
            library.map(|l| unsafe { LoadLibraryExW(&l, None, Default::default()) }.unwrap());
        let held = vec![7u8; mb.parse::<usize>().unwrap() << 20];
        fs::write(std::env::var("TC_DUMP_READY").unwrap(), "").unwrap();
        let _ = std::io::stdin().read(&mut [0]);
        std::hint::black_box(held);
    }

    /// A copy of this test program that holds `mb` MiB. It ends with this value.
    struct Target(Child);

    impl Target {
        fn new(dir: &Path, mb: usize) -> Target {
            Target::with(Command::new(std::env::current_exe().unwrap()), dir, mb)
        }

        fn with(mut command: Command, dir: &Path, mb: usize) -> Target {
            let ready = dir.join("ready");
            let child = command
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

        /// It was not left standing still: it still sees that its input is closed, and ends.
        fn goes_on(mut self) -> bool {
            drop(self.0.stdin.take());
            let begun = Instant::now();
            while begun.elapsed() < Duration::from_secs(10) {
                if let Some(code) = self.0.try_wait().unwrap() {
                    return code.success();
                }
                std::thread::sleep(POLL);
            }
            false
        }

        fn dump(&self, dir: &Path) -> Result<Saved, String> {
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
    ) -> (Result<Saved, String>, Duration) {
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

    /// Only test folders. A junction needs no rights to make.
    #[test]
    fn only_dumps_of_this_run_are_deleted() {
        let dir = test_dir("dump delete");
        let folder = dir.join("dumps");
        fs::create_dir_all(folder.join("sub")).unwrap();
        let make = |p: PathBuf| {
            fs::write(&p, "1234").unwrap();
            SAVED.lock().unwrap().push(p.clone());
            p
        };
        // Never saved by this run.
        let other = folder.join("other.dmp");
        fs::write(&other, "12345").unwrap();
        assert!(delete_saved(&dir, &other)
            .unwrap_err()
            .contains("has not saved"));
        // Saved, but not of the right form.
        for p in [
            make(dir.join("outside.dmp")),
            make(folder.join("sub").join("deep.dmp")),
            make(folder.join("notes.txt")),
        ] {
            assert!(delete_saved(&dir, &p)
                .unwrap_err()
                .contains("not a memory dump"));
            assert!(p.exists());
        }
        let held = make(folder.join("held.dmp"));
        assert_eq!(stored(&dir), (2, 9));
        let open = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&held)
            .unwrap();
        assert_eq!(delete_saved(&dir, &held).unwrap_err(), DELETE_IN_USE);
        let said = delete_all(&dir);
        assert!(
            said.starts_with("Deleted 1 file. 1 file left. Another program"),
            "{said}"
        );
        assert!(!other.exists() && held.exists());
        drop(open);
        delete_saved(&dir, &held).unwrap();
        assert_eq!(
            delete_saved(&dir, &held).unwrap_err(),
            "It is not there any more"
        );

        // A `dumps` folder that is a junction to somewhere else.
        let away = test_dir("dump delete away");
        let kept = away.join("kept.dmp");
        fs::write(&kept, "1").unwrap();
        fs::remove_dir_all(&folder).unwrap();
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&folder, &away])
            .creation_flags(0x0800_0000) // no window
            .output()
            .unwrap();
        assert!(made.status.success());
        SAVED.lock().unwrap().push(folder.join("kept.dmp"));
        assert!(delete_saved(&dir, &folder.join("kept.dmp")).is_err());
        assert_eq!(stored(&dir), (0, 0));
        delete_all(&dir);
        assert!(kept.exists());
        fs::remove_dir(&folder).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&away).unwrap();
    }

    #[test]
    fn a_dump_is_whole_and_old_parts_go() {
        let _one = one();
        let dir = test_dir("dump whole");
        fs::create_dir(dir.join("dumps")).unwrap();
        fs::write(dir.join("dumps").join("old-1-t.dmp.part"), "half").unwrap();
        let target = Target::new(&dir, 64);
        let expected = expected(target.process()).unwrap();
        let saved = target.dump(&dir).unwrap();
        assert!(!saved.without_dotnet);
        let file = saved.file;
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
        assert!(target.goes_on());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_end_of_our_program_leaves_no_file() {
        let _one = one();
        let dir = test_dir("dump stop");
        let target = Target::new(&dir, 512);
        let (answer, _) = during(&target, &dir, || {
            stop();
            assert_eq!(now(), None);
            assert_eq!(files(&dir), Vec::<String>::new());
        });
        assert_eq!(answer.unwrap_err(), "Cancelled");
        drop(target);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Not a test of its own: our program, which the next test ends while it saves.
    #[test]
    #[ignore = "started by other tests"]
    fn saving_child() {
        let Ok(pid) = std::env::var("TC_DUMP_OF") else {
            return;
        };
        let pid = pid.parse().unwrap();
        let rights = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
        // SAFETY: the handle is new and ours.
        let process = unsafe { Owned::new(OpenProcess(rights, false, pid).unwrap()) };
        let dir = PathBuf::from(std::env::var("TC_DUMP_DIR").unwrap());
        let _ = write(*process, pid, &dir, "tc test");
    }

    #[test]
    fn when_our_program_is_killed_the_dump_stops_and_its_file_goes() {
        let dir = test_dir("dump orphan");
        let target = Target::new(&dir, 512);
        let mut ours = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "dump::tests::saving_child", "--ignored"])
            .env("TC_DUMP_OF", target.0.id().to_string())
            .env("TC_DUMP_DIR", &dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let begun = Instant::now();
            while !done() {
                assert!(begun.elapsed() < Duration::from_secs(30), "{what}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let size =
            |name: &String| fs::metadata(dir.join("dumps").join(name)).map_or(0, |m| m.len());
        wait("nothing written", &|| {
            files(&dir).iter().any(|f| size(f) > 1 << 20)
        });
        ours.kill().unwrap();
        ours.wait().unwrap();
        wait("the file stays", &|| files(&dir).is_empty());
        assert!(target.goes_on());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unfinished_file_goes_also_when_it_is_held_for_a_moment() {
        let dir = test_dir("dump held");
        let path = dir.join("x.dmp.part");
        fs::write(&path, "half").unwrap();
        // Without the right for others to delete it.
        let held = fs::File::options().read(true).share_mode(1).open(&path);
        let other = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held.unwrap());
        });
        drop(Part(path.clone()));
        assert!(!path.exists());
        other.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_disk_that_fills_up_stops_it() {
        let _one = one();
        let dir = test_dir("dump full");
        let target = Target::new(&dir, 512);
        let free = |_: &Path| {
            let begun = now().is_some_and(|s| s.written > 0);
            Some(if begun { GIB - 1 } else { 100 * GIB })
        };
        let answer = write_while(target.process(), target.0.id(), &dir, "tc test", free);
        assert_eq!(answer.unwrap_err(), "Not enough free space");
        assert_eq!(files(&dir), Vec::<String>::new());
        assert!(target.goes_on());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_code_of_a_running_program_does_not_hide_the_end() {
        let dir = test_dir("dump 259");
        let mut target = Target::new(&dir, 1);
        assert!(!ended(target.process()));
        // SAFETY: the handle of our own child.
        unsafe { TerminateProcess(target.process(), 259) }.unwrap();
        target.0.wait().unwrap();
        assert!(ended(target.process()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_writer_takes_libraries_of_microsoft_only() {
        let dir = test_dir("dump writer");
        let target = Target::new(&dir, 64);
        let file = fs::File::create(dir.join("file")).unwrap();
        let (child, _pipe) = start_writer(target.process(), &file).unwrap();
        let (mut policy, mut code) = (0u32, 1);
        let mut memory = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: the sizes are those of the values, which outlive the calls.
        unsafe {
            let to = (&raw mut policy).cast();
            GetProcessMitigationPolicy(*child, ProcessSignaturePolicy, to, 4).unwrap();
            WaitForSingleObject(*child, 30_000);
            GetExitCodeProcess(*child, &mut code).unwrap();
            let size = size_of_val(&memory) as u32;
            GetProcessMemoryInfo(*child, &mut memory, size).unwrap();
        }
        assert_eq!((policy & 1, code), (1, 0));
        println!(
            "writer: at most {} KiB private, {} KiB in all",
            memory.PeakPagefileUsage >> 10,
            memory.PeakWorkingSetSize >> 10
        );
        drop((file, target));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_writer_started_by_hand_does_nothing() {
        for input in [&b""[..], &[255; 16], &[0; 100]] {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(WRITER)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0)
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(E_INVALIDARG.0));
        }
    }

    #[test]
    fn data_for_dotnet_is_there_or_missed() {
        let _one = one();
        let dir = test_dir("dump dotnet");
        // The name of the .NET runtime, and no library that knows it.
        let system = Path::new(crate::apps::windows_dir()).join("System32");
        fs::copy(system.join("version.dll"), dir.join("coreclr.dll")).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env("TC_DUMP_LOAD", dir.join("coreclr.dll"));
        let target = Target::with(command, &dir, 1);
        assert!(target.dump(&dir).unwrap().without_dotnet);
        assert!(target.goes_on());

        // A real one, made by the compiler that is part of Windows.
        let source = dir.join("a.cs");
        fs::write(&source, "class A { static void Main() { System.IO.File.WriteAllText(System.Environment.GetEnvironmentVariable(\"TC_DUMP_READY\"), \"\"); System.Console.In.Read(); } }").unwrap();
        let net =
            Path::new(crate::apps::windows_dir()).join(r"Microsoft.NET\Framework64\v4.0.30319");
        let made = Command::new(net.join("csc.exe"))
            .args(["/nologo", "/platform:x64", "/out:a.exe", "a.cs"])
            .current_dir(&dir)
            .creation_flags(CREATE_NO_WINDOW.0)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        fs::remove_file(dir.join("ready")).unwrap();
        let target = Target::with(Command::new(dir.join("a.exe")), &dir, 1);
        assert!(!target.dump(&dir).unwrap().without_dotnet);
        assert!(target.goes_on());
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
        let file = target.dump(&dir).unwrap().file;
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
