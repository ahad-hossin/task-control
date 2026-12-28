//! What has a file or folder open. S7.
//!
//! Nothing is changed or closed. Two sources: the Restart Manager, which is fast for many files and
//! knows names and services, and the kernel's own list of the users of one file, which also works for
//! folders and long paths, but takes 12 ms for each.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use windows::core::{Error, Owned, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Wdk::Storage::FileSystem::{
    FileProcessIdsUsingFileInformation, NtQueryInformationFile,
};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_MORE_DATA,
    ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, HANDLE, STATUS_INFO_LENGTH_MISMATCH,
    WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetFinalPathNameByHandleW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::RestartManager::{
    RmCritical, RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
    RM_PROCESS_INFO, RM_UNIQUE_PROCESS,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    IsProcessCritical, OpenProcess, CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    FOS_NOCHANGEDIR, FOS_NODEREFERENCELINKS, FOS_NOVALIDATE, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};

use crate::apps::clean;
use crate::lang::{self, Lang};
use crate::model::ProcKey;
use crate::sample::nt::Snapshot;

/// Of a folder: how many files are checked, and for how long.
const MAX_FILES: u32 = 20_000;
const MAX_TIME: Duration = Duration::from_secs(10);
/// Then the drive counts as one that does not answer.
const LIMIT: Duration = Duration::from_secs(30);
/// Files in one question to the Restart Manager. It cannot be stopped, and takes 12 ms for each file
/// that it may not open itself.
const BLOCK: usize = 100;

const NETWORK: &str =
    n!("This is on another PC or a network drive. Task Control can only check drives of this PC.");
/// What this cannot see.
const NOT_SEEN: &str = n!("It can still be in use: Windows itself, drivers such as a virus scanner, other PCs, WSL and virtual machines are not shown here.");

#[derive(Clone, PartialEq, Debug)]
pub struct Holder {
    pub key: ProcKey,
    pub name: String,
    pub service: Option<String>,
    /// Windows needs it to run.
    pub critical: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Found {
    pub holders: Vec<Holder>,
    /// How many files were checked, and whether those were all.
    pub files: u32,
    pub complete: bool,
}

impl Found {
    /// The result in words. Show it also when there are holders: it says when not all was checked.
    pub fn words(&self) -> String {
        let mut text = vec![match self.holders.len() {
            0 => t!("No program was found that has it open.").into(),
            n => tn!(n, "{n} program has it open.", "{n} programs have it open."),
        }];
        if !self.complete {
            text.push(tf!(
                "Only {n} files were checked: there are too many, or some could not be read.",
                n = self.files
            ));
        }
        if self.holders.is_empty() {
            text.push(lang::get(NOT_SEEN).into());
        }
        text.join(" ")
    }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().collect()
}

/// `path` as Windows takes it at any length.
fn verbatim(path: &Path) -> PathBuf {
    match path.components().next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => {
            let mut s = std::ffi::OsString::from(r"\\?\");
            s.push(path);
            s.into()
        }
        _ => path.into(),
    }
}

/// `path` as the Restart Manager takes it. `None` for one that it cannot check: it says of too long
/// paths that nothing holds them, and takes names that end with a dot or a space for others.
fn for_manager(path: &Path) -> Option<HSTRING> {
    let w = wide(path);
    let plain = w.strip_prefix(&[92, 92, 63, 92])?; // \\?\
    let odd = plain
        .split(|c| *c == 92)
        .any(|part| part.last().is_some_and(|c| [32, 46].contains(c)));
    (plain.get(1) == Some(&58) && plain.len() < 260 && !odd).then(|| HSTRING::from_wide(plain))
}

fn open(path: &Path, follow: bool) -> windows::core::Result<Owned<HANDLE>> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS; // or folders cannot be opened
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    // SAFETY: the path outlives the call; the handle is new and has no other owner. With this right
    // alone it gets in nobody's way, and nobody in its way.
    unsafe {
        let handle = CreateFileW(
            &HSTRING::from(path),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )?;
        Ok(Owned::new(handle))
    }
}

/// The processes that use the file or folder: open, as a loaded library, or to work in.
pub(crate) fn users(h: HANDLE) -> windows::core::Result<Vec<u32>> {
    // The count, and the process IDs from the next multiple of 8 bytes on.
    let mut buf = vec![0usize; 512];
    loop {
        let mut io = IO_STATUS_BLOCK::default();
        // SAFETY: the pointer and length describe `buf`.
        let status = unsafe {
            NtQueryInformationFile(
                h,
                &mut io,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf[..]) as u32,
                FileProcessIdsUsingFileInformation,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && buf.len() < 1 << 20 {
            buf = vec![0; buf.len() * 4];
            continue;
        }
        status.ok()?;
        let n = buf[0] as u32 as usize;
        return Ok(buf[1..].iter().take(n).map(|pid| *pid as u32).collect());
    }
}

struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is ours. An open one counts against a limit of 64.
        let _ = unsafe { RmEndSession(self.0) };
    }
}

/// Asks the Restart Manager for the users of files and for details of processes. One file that it
/// cannot check fails all of them.
fn manager(files: &[HSTRING], procs: &[RM_UNIQUE_PROCESS]) -> Result<Vec<Holder>, WIN32_ERROR> {
    let ok = |e: WIN32_ERROR| if e == ERROR_SUCCESS { Ok(()) } else { Err(e) };
    let mut session = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let files: Vec<PCWSTR> = files.iter().map(|f| PCWSTR(f.as_ptr())).collect();
    // Room for all at once: every call finds them anew.
    let mut list = vec![RM_PROCESS_INFO::default(); 512];
    // SAFETY: the buffers have the lengths that are given, and outlive the calls.
    unsafe {
        ok(RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())))?;
        let session = Session(session);
        let files = (!files.is_empty()).then_some(&files[..]);
        let procs = (!procs.is_empty()).then_some(procs);
        ok(RmRegisterResources(session.0, files, procs, None))?;
        loop {
            let (mut need, mut n, mut why) = (0, list.len() as u32, 0);
            let res = RmGetList(
                session.0,
                &mut need,
                &mut n,
                Some(list.as_mut_ptr()),
                &mut why,
            );
            if res == ERROR_MORE_DATA && list.len() < 1 << 16 {
                // Some more, because it can grow until the next call.
                list.resize(
                    (need as usize).max(list.len()) + 16,
                    RM_PROCESS_INFO::default(),
                );
                continue;
            }
            ok(res)?;
            list.truncate(n as usize);
            break;
        }
    }
    let text = |b: &[u16]| {
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        clean(&String::from_utf16_lossy(&b[..end]), 128)
    };
    let holder = |p: &RM_PROCESS_INFO| {
        let start = p.Process.ProcessStartTime;
        Holder {
            key: ProcKey {
                pid: p.Process.dwProcessId,
                start: i64::from(start.dwHighDateTime) << 32 | i64::from(start.dwLowDateTime),
            },
            name: text(&p.strAppName),
            service: Some(text(&p.strServiceShortName)).filter(|s| !s.is_empty()),
            critical: p.ApplicationType == RmCritical,
        }
    };
    Ok(list.iter().map(holder).collect())
}

fn now() -> i64 {
    // SAFETY: plain call.
    let t = unsafe { GetSystemTimeAsFileTime() };
    i64::from(t.dwHighDateTime) << 32 | i64::from(t.dwLowDateTime)
}

fn critical(pid: u32) -> bool {
    // SAFETY: `yes` outlives the call and the handle is closed after it.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return pid <= 4; // the kernel, which nobody can open
        };
        let (h, mut yes) = (Owned::new(h), BOOL(0));
        IsProcessCritical(*h, &mut yes).is_ok() && yes.as_bool()
    }
}

struct Search {
    until: Instant,
    holders: HashMap<ProcKey, Holder>,
    /// From `users`, with the time of the question.
    pids: HashMap<u32, i64>,
    files: u32,
    complete: bool,
}

impl Search {
    /// Files with their paths from `verbatim`.
    fn files(&mut self, files: &[PathBuf]) {
        let (mut near, mut far) = (Vec::new(), Vec::new());
        for f in files {
            match for_manager(f) {
                Some(path) => near.push((path, f)),
                None => far.push(f),
            }
        }
        self.many(&near);
        for f in far {
            self.one(f);
        }
    }

    fn many(&mut self, files: &[(HSTRING, &PathBuf)]) {
        if files.is_empty() || self.late() {
            return;
        }
        let paths: Vec<HSTRING> = files.iter().map(|f| f.0.clone()).collect();
        match manager(&paths, &[]) {
            Ok(found) => {
                self.files += files.len() as u32;
                self.holders.extend(found.into_iter().map(|h| (h.key, h)));
            }
            Err(_) if files.len() > 1 => {
                let (a, b) = files.split_at(files.len() / 2);
                self.many(a);
                self.many(b);
            }
            Err(_) => self.one(files[0].1),
        }
    }

    /// A file on its own.
    fn one(&mut self, file: &Path) {
        if !self.late() && self.ask(file) {
            self.files += 1;
        }
    }

    /// Asks the kernel. One that has been deleted meanwhile is held by nobody.
    fn ask(&mut self, path: &Path) -> bool {
        let t = now();
        match open(path, false).and_then(|h| users(*h)) {
            Ok(pids) => self.pids.extend(pids.into_iter().map(|pid| (pid, t))),
            Err(e) if gone(&e) => {}
            Err(_) => {
                self.complete = false;
                return false;
            }
        }
        true
    }

    fn late(&mut self) -> bool {
        let late = Instant::now() >= self.until;
        if late {
            self.complete = false;
        }
        late
    }

    /// Everything below a folder, without following links.
    fn folder(&mut self, root: &Path, max_files: u32) {
        let mut folders = vec![root.to_path_buf()];
        let (mut at, mut seen, mut block) = (0, 0, Vec::new());
        'walk: while at < folders.len() {
            let Ok(entries) = std::fs::read_dir(&folders[at]) else {
                self.complete = false;
                at += 1;
                continue;
            };
            at += 1;
            for entry in entries {
                if self.late() {
                    break 'walk;
                }
                let Some((path, kind)) = entry
                    .ok()
                    .and_then(|e| Some((e.path(), e.file_type().ok()?)))
                else {
                    self.complete = false;
                    continue;
                };
                if kind.is_dir() {
                    folders.push(path);
                } else if !kind.is_symlink() {
                    if seen == max_files {
                        self.complete = false;
                        break 'walk;
                    }
                    seen += 1;
                    block.push(path);
                    if block.len() == BLOCK {
                        self.files(&std::mem::take(&mut block));
                    }
                }
            }
        }
        self.files(&block);
        // A program that works in a folder holds it, too. The first one has been asked already.
        for f in &folders[1..] {
            if self.late() {
                break;
            }
            self.ask(f);
        }
    }

    /// Adds what the kernel named by number only.
    fn name_pids(&mut self) -> windows::core::Result<()> {
        for h in self.holders.keys() {
            self.pids.remove(&h.pid);
        }
        if self.pids.is_empty() {
            return Ok(());
        }
        let mut ask = Vec::new();
        for p in Snapshot::default().take()? {
            // One that started after the question has the number of one that has ended.
            if self.pids.get(&p.key.pid).is_none_or(|t| p.key.start > *t) {
                continue;
            }
            let mut u = RM_UNIQUE_PROCESS {
                dwProcessId: p.key.pid,
                ..Default::default()
            };
            u.ProcessStartTime.dwHighDateTime = (p.key.start >> 32) as u32;
            u.ProcessStartTime.dwLowDateTime = p.key.start as u32;
            ask.push(u);
            let holder = Holder {
                key: p.key,
                name: clean(&p.image, 128),
                service: None,
                critical: critical(p.key.pid),
            };
            self.holders.insert(p.key, holder);
        }
        if ask.is_empty() {
            return Ok(()); // all have ended
        }
        // The same names as those that came from there. Without an answer the short ones stay.
        for h in manager(&[], &ask).unwrap_or_default() {
            if let Some(old) = self.holders.get_mut(&h.key).filter(|_| !h.name.is_empty()) {
                *old = Holder {
                    critical: h.critical || old.critical,
                    ..h
                };
            }
        }
        Ok(())
    }

    fn done(mut self) -> Found {
        if self.name_pids().is_err() {
            self.complete = false;
        }
        let mut holders: Vec<Holder> = self.holders.into_values().collect();
        holders.sort_by_cached_key(|h| (h.name.to_lowercase(), h.key.pid));
        Found {
            holders,
            files: self.files,
            complete: self.complete,
        }
    }
}

fn gone(e: &Error) -> bool {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
        .iter()
        .any(|w| e.code() == w.to_hresult())
}

fn words(e: Error) -> String {
    const LOCKED_VOLUME: i32 = 0x8031_0000u32 as i32; // FVE_E_LOCKED_VOLUME
    let is = |w: WIN32_ERROR| e.code() == w.to_hresult();
    if gone(&e) || is(ERROR_INVALID_NAME) {
        t!("This file or folder does not exist.").into()
    } else if is(ERROR_ACCESS_DENIED) {
        t!("Windows does not let Task Control look at this file or folder.").into()
    } else if is(ERROR_NOT_READY) {
        t!("There is no disk in this drive.").into()
    } else if e.code().0 == LOCKED_VOLUME {
        t!("This drive is locked. Unlock it first.").into()
    } else {
        tf!("Windows could not look at it: {why}", why = e.message())
    }
}

/// Whether the path leads to another PC. Asks no other PC for it.
fn on_network(path: &Path) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    match path.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                let root = HSTRING::from(format!(r"{}:\", d as char));
                // SAFETY: the text outlives the call.
                unsafe { GetDriveTypeW(&root) == DRIVE_REMOTE }
            }
            _ => false,
        },
        _ => false,
    }
}

fn search(path: &Path, max_files: u32, max_time: Duration) -> Result<Found, String> {
    if !path.is_absolute() {
        return Err(t!(r"Type the whole path, such as C:\Folder\File.txt.").into());
    }
    if on_network(path) {
        return Err(lang::get(NETWORK).into());
    }
    // Takes out `..` and the like, which Windows does not do for the long form.
    let path = std::path::absolute(path).map_err(|e| words(e.into()))?;
    if path.as_os_str().as_encoded_bytes().starts_with(br"\\.\") {
        return Err(t!("This is not a file or folder.").into()); // a device, also by a name such as NUL
    }
    let path = verbatim(&path);
    let t = now();
    let h = open(&path, true).map_err(words)?;
    // Where it really is, behind links.
    let mut buf = vec![0u16; 1 << 15];
    // SAFETY: the handle is open, and the call gets the length of the buffer.
    let n = unsafe { GetFinalPathNameByHandleW(*h, &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) };
    let real = match buf.get(..n as usize) {
        Some(p) if n > 0 => PathBuf::from(std::ffi::OsString::from_wide(p)),
        _ => path,
    };
    if on_network(&real) {
        return Err(lang::get(NETWORK).into());
    }
    let folder = std::fs::metadata(&real)
        .map_err(|e| words(e.into()))?
        .is_dir();
    let mut s = Search {
        until: Instant::now() + max_time,
        holders: HashMap::new(),
        pids: HashMap::new(),
        files: 0,
        complete: true,
    };
    let direct = users(*h);
    drop(h);
    let direct_ok = direct.is_ok();
    if let Ok(pids) = &direct {
        s.pids.extend(pids.iter().map(|pid| (*pid, t)));
    }
    if folder {
        s.complete = direct_ok;
        s.folder(&real, max_files);
    } else {
        let asked = for_manager(&real).map(|p| manager(&[p], &[]));
        match (asked, direct) {
            (Some(Ok(found)), _) => s.holders.extend(found.into_iter().map(|h| (h.key, h))),
            (_, Err(e)) => return Err(words(e)),
            _ => {}
        }
        s.files = 1;
    }
    Ok(s.done())
}

/// Finds the programs that have a file open, or a folder or anything in it. Takes up to 30 s.
pub fn find(path: &Path) -> Result<Found, String> {
    let (tx, rx) = channel();
    let path = path.to_path_buf();
    let run = move || {
        let _ = tx.send(search(&path, MAX_FILES, MAX_TIME));
    };
    // A drive can keep a thread waiting for good.
    if std::thread::Builder::new()
        .name("locks".into())
        .spawn(run)
        .is_err()
    {
        return Err(t!("Windows has no room for another thread. Try again.").into());
    }
    let answer = rx.recv_timeout(LIMIT);
    answer.unwrap_or_else(|_| Err(t!("This drive does not answer. Try again later.").into()))
}

/// Lets the user choose a file or a folder, in a process of its own: the window loads other
/// programs' extensions, which must stay out of this one. Blocks until it is closed.
pub fn pick(folder: bool) -> Option<PathBuf> {
    let mut cmd = Command::new(std::env::current_exe().ok()?);
    // It does not open our settings, so it is told the language.
    let said = match lang::chosen() {
        Lang::German => "de",
        Lang::Spanish => "es",
        _ => "en",
    };
    cmd.args(["--pick", if folder { "folder" } else { "file" }, said]);
    picked(cmd)
}

fn picked(mut cmd: Command) -> Option<PathBuf> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child.stdout.take()?.read_to_end(&mut bytes);
    if !child.wait().ok()?.success() || read.is_err() || bytes.is_empty() {
        return None;
    }
    let path: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    Some(std::ffi::OsString::from_wide(&path).into())
}

/// That process: `--pick`. Prints the path as UTF-16 and returns its exit code, 0 when there is one.
pub fn pick_child(folder: bool) -> i32 {
    // SAFETY: the calls are made on this thread, which has COM until the process ends, and the text
    // is freed after its last use.
    let path = unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let choose = || -> windows::core::Result<Vec<u16>> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let mut options = dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_FILEMUSTEXIST
                | FOS_NOCHANGEDIR
                | FOS_NODEREFERENCELINKS
                | FOS_DONTADDTORECENT;
            options |= if folder {
                FOS_PICKFOLDERS
            } else {
                FOS_NOVALIDATE // or it refuses files in use, which are the ones wanted here
            };
            dialog.SetOptions(options)?;
            dialog.SetTitle(&HSTRING::from(if folder {
                t!("Choose a folder")
            } else {
                t!("Choose a file")
            }))?;
            dialog.Show(None)?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.as_wide().to_vec();
            CoTaskMemFree(Some(name.0.cast()));
            Ok(path)
        };
        choose()
    };
    let Ok(path) = path else {
        return 1;
    };
    let bytes: Vec<u8> = path.iter().flat_map(|c| c.to_le_bytes()).collect();
    let mut out = std::io::stdout();
    i32::from(out.write_all(&bytes).and_then(|()| out.flush()).is_err())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::test_dir;
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader};
    use std::os::windows::fs::OpenOptionsExt;
    use std::process::Child;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    use windows::Win32::UI::Controls::{EM_REPLACESEL, EM_SETSEL};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetClassNameW, GetDlgItem, GetWindowThreadProcessId,
        IsWindowVisible, PostMessageW, SendMessageW, BM_CLICK,
    };

    /// Not a test of its own: the child process of the others. It holds what `TC_HOLD` says until
    /// its input is closed, which also happens when the test that started it ends.
    #[test]
    #[ignore = "started by other tests"]
    fn holding_child() {
        let Ok(what) = std::env::var("TC_HOLD") else {
            return;
        };
        let (how, path) = what.split_once('|').unwrap();
        let mut _open = None;
        match how {
            "file" => {
                _open = Some(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(0)
                        .open(path)
                        .unwrap(),
                )
            }
            "library" => {
                unsafe { LoadLibraryW(&HSTRING::from(path)) }.unwrap();
            }
            "folder" => std::env::set_current_dir(path).unwrap(),
            _ => unreachable!(),
        }
        println!("\nholding");
        let _ = std::io::stdin().read(&mut [0]);
    }

    struct Holding(Child, ProcKey);

    impl Drop for Holding {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn hold(how: &str, path: &Path) -> Holding {
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "system::locks::tests::holding_child",
                "--ignored",
                "--nocapture",
            ])
            .env("TC_HOLD", format!("{how}|{}", path.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut child = Holding(child, ProcKey { pid, start: 0 });
        let mut lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap() == "holding"));
        let mut all = Snapshot::default();
        let all = all.take().unwrap();
        child.1 = all.iter().find(|p| p.key.pid == pid).unwrap().key;
        child
    }

    /// The keys of the holders, which must have a name.
    fn keys(found: &Found) -> Vec<ProcKey> {
        assert!(found
            .holders
            .iter()
            .all(|h| !h.name.is_empty() && !h.critical));
        found.holders.iter().map(|h| h.key).collect()
    }

    fn remove(dir: &Path) {
        std::fs::remove_dir_all(verbatim(dir)).unwrap();
    }

    #[test]
    fn a_file() {
        let dir = test_dir("locks-file");
        let file = dir.join("a b \u{fc}.txt");
        std::fs::write(&file, "x").unwrap();
        let free = find(&file).unwrap();
        let want = Found {
            holders: Vec::new(),
            files: 1,
            complete: true,
        };
        assert_eq!(free, want);

        let held = hold("file", &file);
        let found = find(&file).unwrap();
        assert_eq!(
            (keys(&found), found.files, found.complete),
            (vec![held.1], 1, true)
        );
        assert_eq!(
            keys(&find(&dir.join(r"x\..").join("a b \u{fc}.txt")).unwrap()),
            [held.1]
        );
        drop(held);
        assert_eq!(find(&file).unwrap(), want);

        let library = dir.join("lib.dll");
        std::fs::copy(r"C:\Windows\System32\version.dll", &library).unwrap();
        let held = hold("library", &library);
        assert_eq!(keys(&find(&library).unwrap()), [held.1]);
        drop(held);
        remove(&dir);
    }

    #[test]
    fn paths_the_manager_gets_wrong() {
        let dir = test_dir("locks-long");
        let mut deep = verbatim(&dir);
        deep.extend(["d".repeat(120), "e".repeat(120), "f".repeat(120)]);
        std::fs::create_dir_all(&deep).unwrap();
        for file in [deep.join("long.txt"), verbatim(&dir).join("dot.")] {
            std::fs::write(&file, "x").unwrap();
            assert!(for_manager(&file).is_none());
            let held = hold("file", &file);
            assert_eq!(keys(&find(&file).unwrap()), [held.1]);
            if file.ends_with("long.txt") {
                // As a user types it.
                let plain = file.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
                assert_eq!(keys(&find(Path::new(plain)).unwrap()), [held.1]);
            }
            let found = find(&dir).unwrap();
            assert_eq!((keys(&found), found.complete), (vec![held.1], true));
        }
        remove(&dir);
    }

    #[test]
    fn a_folder() {
        let dir = test_dir("locks-folder");
        let sub = dir.join(r"one\two");
        std::fs::create_dir_all(&sub).unwrap();
        for i in 0..5 {
            std::fs::write(sub.join(format!("{i}.txt")), "x").unwrap();
        }
        // A link back to the start. A junction needs no rights.
        let status = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([sub.join("loop"), dir.clone()])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .status();
        assert!(status.unwrap().success());
        let found = find(&dir).unwrap();
        assert_eq!(
            (found.holders.len(), found.files, found.complete),
            (0, 5, true)
        );

        let held = hold("file", &sub.join("3.txt"));
        let found = find(&dir).unwrap();
        assert_eq!(
            (keys(&found), found.files, found.complete),
            (vec![held.1], 5, true)
        );
        assert_eq!(
            keys(&find(&sub.join("loop")).unwrap()),
            [held.1],
            "through a link"
        );
        drop(held);
        // One that only works in it, or below it.
        for at in [&dir, &sub] {
            let held = hold("folder", at);
            assert_eq!(keys(&find(&dir).unwrap()), [held.1]);
        }

        let some = search(&dir, 3, MAX_TIME).unwrap();
        assert_eq!((some.files, some.complete), (3, false));
        assert!(some.words().contains("Only 3 files"), "{}", some.words());
        let all = search(&dir, 5, MAX_TIME).unwrap();
        assert_eq!((all.files, all.complete), (5, true));
        let late = search(&dir, 5, Duration::ZERO).unwrap();
        assert_eq!((late.files, late.complete), (0, false));
        std::fs::remove_dir(sub.join("loop")).unwrap();
        remove(&dir);
    }

    #[test]
    fn no_session_is_left() {
        let file = [HSTRING::from(std::env::current_exe().unwrap().as_path())];
        for _ in 0..100 {
            let found = manager(&file, &[]).unwrap(); // more than 64 at a time fail
            assert!(found.iter().any(|h| h.key.pid == std::process::id()));
        }
    }

    #[test]
    fn what_cannot_be_checked() {
        let says = |p: &str| find(Path::new(p)).unwrap_err();
        let start = Instant::now();
        for p in [
            r"\\no-such-pc\share\a.txt",
            r"\\?\UNC\no-such-pc\share\a.txt",
            r"\\wsl.localhost\x\a",
        ] {
            assert_eq!(says(p), NETWORK, "{p}");
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "nobody is asked for it"
        );
        for p in ["", "a.txt", r"\a.txt", "C:", "C:a.txt"] {
            assert!(says(p).starts_with("Type the whole path"), "{p}");
        }
        for p in [
            r"C:\no such folder\a",
            r"C:\Windows\no such file",
            r"C:\a?b",
        ] {
            assert_eq!(says(p), "This file or folder does not exist.", "{p}");
        }
        for p in [r"\\.\PhysicalDrive0", r"C:\Windows\..\nul"] {
            assert_eq!(says(p), "This is not a file or folder.", "{p}");
        }
        let none = Found {
            holders: Vec::new(),
            files: 1,
            complete: true,
        };
        assert!(
            none.words().ends_with(NOT_SEEN),
            "nobody found is not proof"
        );
    }

    #[test]
    fn picked_path() {
        let say = |bytes: &str, code: u32| {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-Command"]).arg(format!(
                "$b = [Text.Encoding]::Unicode.GetBytes({bytes}); \
                 [Console]::OpenStandardOutput().Write($b, 0, $b.Length); exit {code}"
            ));
            picked(c)
        };
        let path = PathBuf::from("C:\\a \u{e4}\u{65e5}.txt");
        assert_eq!(
            say(r"'C:\a ' + [char]0xe4 + [char]0x65e5 + '.txt'", 0),
            Some(path)
        );
        assert_eq!(say("'C:'", 1), None, "cancelled");
        assert_eq!(say("''", 0), None);
    }

    #[test]
    #[ignore = "counts the handles of the whole process, so it runs alone"]
    fn no_handle_is_left() {
        let count = || {
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().join("..").join("incremental");
        println!("before: {}", count());
        let mut counts = Vec::new();
        for _ in 0..5 {
            for _ in 0..20 {
                assert!(!find(&exe).unwrap().holders.is_empty());
                let _ = search(&dir, 50, MAX_TIME);
            }
            counts.push(count());
        }
        println!("{counts:?}");
        assert!(counts[4] <= counts[0] + 5, "{counts:?}");
    }

    /// Not a test of its own: the window of `picks`.
    #[test]
    #[ignore = "started by another test"]
    fn picking_child() {
        if let Ok(what) = std::env::var("TC_PICK") {
            std::process::exit(pick_child(what == "folder"));
        }
    }

    unsafe extern "system" fn add(h: HWND, to: LPARAM) -> BOOL {
        (*(to.0 as *mut Vec<HWND>)).push(h);
        true.into()
    }

    fn class(h: HWND) -> String {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n as usize])
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn picks() {
        let dir = test_dir("locks-pick");
        let file = dir.join("in use \u{e4}.txt");
        std::fs::write(&file, "x").unwrap();
        let _held = hold("file", &file); // the file that is in use is the one wanted
        const OK: usize = 1;
        const CANCEL: usize = 2;
        for (what, path, button) in [
            ("file", &file, OK),
            ("folder", &dir, OK),
            ("file", &file, CANCEL),
        ] {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "system::locks::tests::picking_child",
                    "--ignored",
                    "--nocapture",
                ])
                .env("TC_PICK", what)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let until = Instant::now() + Duration::from_secs(30);
            let (window, edit) = loop {
                assert!(Instant::now() < until, "no window");
                std::thread::sleep(Duration::from_millis(300));
                let mut top: Vec<HWND> = Vec::new();
                let _ = unsafe { EnumWindows(Some(add), LPARAM(&raw mut top as isize)) };
                let mine = top.into_iter().find(|h| {
                    let mut pid = 0;
                    unsafe { GetWindowThreadProcessId(*h, Some(&mut pid)) };
                    pid == child.id()
                        && class(*h) == "#32770"
                        && unsafe { IsWindowVisible(*h) }.as_bool()
                });
                let Some(window) = mine else { continue };
                let mut below: Vec<HWND> = Vec::new();
                let _ = unsafe {
                    EnumChildWindows(Some(window), Some(add), LPARAM(&raw mut below as isize))
                };
                if let Some(edit) = below.into_iter().find(|h| class(*h) == "Edit") {
                    break (window, edit);
                }
            };
            let text = HSTRING::from(path.as_path());
            // Again and again: it can still be filling itself.
            while child.try_wait().unwrap().is_none() {
                if Instant::now() > until {
                    child.kill().unwrap();
                    panic!("it stays open");
                }
                unsafe {
                    // Typed, not set: it does not look at a text that nobody changed.
                    let typed = LPARAM(text.as_ptr() as isize);
                    SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    SendMessageW(edit, EM_REPLACESEL, None, Some(typed));
                    if let Ok(button) = GetDlgItem(Some(window), button as i32) {
                        let _ = PostMessageW(Some(button), BM_CLICK, WPARAM(0), LPARAM(0));
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let mut out = Vec::new();
            child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
            let code = child.wait().unwrap().code();
            let bytes: Vec<u8> = wide(path).iter().flat_map(|c| c.to_le_bytes()).collect();
            println!("{what} {button}: {code:?}, {} bytes", out.len());
            assert_eq!(code, Some(i32::from(button == CANCEL)));
            assert_eq!(out.ends_with(&bytes), button == OK);
        }
        drop(_held);
        remove(&dir);
    }

    /// Time and result for the folder in `TC_FOLDER`. Changes nothing.
    #[test]
    #[ignore = "looks at the folder in TC_FOLDER"]
    fn a_large_folder() {
        for dir in std::env::var("TC_FOLDER")
            .unwrap_or(r"C:\Windows\System32".into())
            .split('|')
        {
            let start = Instant::now();
            match find(Path::new(dir)) {
                Ok(f) => println!(
                    "{dir}: {:?}, {} files, all {}, {} holders, {} critical, {} services",
                    start.elapsed(),
                    f.files,
                    f.complete,
                    f.holders.len(),
                    f.holders.iter().filter(|h| h.critical).count(),
                    f.holders.iter().filter(|h| h.service.is_some()).count(),
                ),
                Err(e) => println!("{dir}: {:?}, {e}", start.elapsed()),
            }
        }
    }
}
