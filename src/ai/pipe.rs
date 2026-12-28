//! The named pipe between the translator (`--mcp`, without administrator rights) and the running
//! program.
//!
//! Whoever is at the other end is treated as hostile: any program of the user can open the pipe.
//! So nothing here panics or indexes, every step has a time limit and ends at once when the server
//! is to stop, and there is one connection at a time, which `next` hands out.
//!
//! On the pipe, a message is its length (`u32`, little endian) and its bytes. A connection is one
//! request, one answer, and the client's hanging up, by which the server knows that it has read.

use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::core::{Owned, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, FILETIME, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::SE_KERNEL_OBJECT;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetLongPathNameW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, FILE_SHARE_READ, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::{
    GetSystemDirectoryW, GetSystemTimeAsFileTime, GetSystemWow64DirectoryW,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    SetEvent, WaitForMultipleObjects, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::ai::wire::{encode_answer, Status, MAX_ANSWER, MAX_REQUEST};
use crate::facts::{self, Sign};
use crate::model::ProcKey;
use crate::open;
use crate::sample::nt::{ProcRaw, Snapshot};
use crate::setup::{self, name};
use crate::single::{self, describe_handle, wide, Sd, Who};

pub const NAME: &str = name!(r"\\.\pipe\TaskControl.Ai", "");

/// What a client may do: read, write, and see whose pipe it is. Not `FILE_CREATE_PIPE_INSTANCE`
/// (4), which `GENERIC_WRITE` holds, so a client must ask for exactly this.
const CLIENT: u32 = 0x12008b;

/// For a request to come in, and for an answer to be taken.
const READ: Duration = Duration::from_secs(2);
const WRITE: Duration = Duration::from_secs(2);
/// For hash and signature of the program that asks. Only once for each start of it.
const CHECK: Duration = Duration::from_secs(10);
/// For the translator, from the first try to the end of the answer. MCP clients give up at 60 s.
const ASK: Duration = Duration::from_secs(45);
/// A larger program is not hashed, or one with something endless behind it would keep us reading.
const MAX_PROGRAM: u64 = 1 << 30;
/// `cmd.exe` between the program that asks and the translator.
const MAX_SHELLS: usize = 2;
/// Files being read at the same time, if somebody comes with one slow program after the other.
const MAX_CHECKS: usize = 2;
/// Programs whose hash and signature are remembered.
const MAX_KNOWN: usize = 8;

// The feature with these is not switched on in Cargo.toml.
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 8;
extern "system" {
    fn CreateNamedPipeW(
        name: PCWSTR,
        open_mode: u32,
        pipe_mode: u32,
        max_instances: u32,
        out_size: u32,
        in_size: u32,
        default_timeout: u32,
        attributes: *const SECURITY_ATTRIBUTES,
    ) -> HANDLE;
    fn ConnectNamedPipe(pipe: HANDLE, overlapped: *mut OVERLAPPED) -> BOOL;
    fn DisconnectNamedPipe(pipe: HANDLE) -> BOOL;
    fn GetNamedPipeClientProcessId(pipe: HANDLE, pid: *mut u32) -> BOOL;
    fn WaitNamedPipeW(name: PCWSTR, ms: u32) -> BOOL;
}

/// The rights of the pipe: Administrators own it and may do all, this user gets `CLIENT`, network
/// logons and programs below medium integrity get nothing. `None` if Windows does not name the user.
pub fn rights() -> Option<String> {
    Some(format!("O:BA{}", rules(&single::user_sid().ok()?)))
}

fn rules(user: &str) -> String {
    format!("D:P(D;;GA;;;NU)(A;;FA;;;BA)(A;;{CLIENT:#x};;;{user})S:(ML;;NWNRNX;;;ME)")
}

/// Why there is no server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoServer {
    /// Another program has the name.
    Taken,
    /// Windows refused for another reason.
    Failed,
}

pub struct Server {
    pipe: Owned<HANDLE>,
    /// Of the one transfer that goes on at a time.
    event: Owned<HANDLE>,
    known: Known,
}

// SAFETY: handles are numbers valid in every thread, and `next` needs the server for itself alone.
unsafe impl Send for Server {}

/// Who the programs are that asked before. One keeps its entry for as long as it runs, since
/// nobody can put another file under a running program.
type Known = Arc<Mutex<Vec<(ProcKey, Caller)>>>;

/// A connected translator. Hangs up when dropped.
pub struct Conn<'a> {
    server: &'a Server,
    stop: HANDLE,
    /// Held, so that its ID stays its own.
    client: Process,
}

/// Who started the translator.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Caller {
    /// As the file system has it. Chosen by whoever made the file: `apps::clean` before showing it.
    pub path: String,
    /// Only of a valid signature.
    pub signer: Option<String>,
    /// Never `None` from `Conn::caller`.
    pub sha256: Option<[u8; 32]>,
}

/// There is no server of ours to talk to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Absent {
    NotRunning,
    /// Task Control runs, but AI access is switched off in it or not to be had.
    Off,
}

fn absent() -> Absent {
    if single::running(single::SHOW_EVENT) {
        Absent::Off
    } else {
        Absent::NotRunning
    }
}

/// What ends the server, also in the middle of a connection.
pub struct Stop(Owned<HANDLE>);

// SAFETY: an event handle is a number valid in every thread.
unsafe impl Send for Stop {}
unsafe impl Sync for Stop {}

impl Stop {
    pub fn new() -> Option<Arc<Stop>> {
        Some(Arc::new(Stop(new_event()?)))
    }

    pub fn handle(&self) -> HANDLE {
        *self.0
    }

    pub fn set(&self) {
        // SAFETY: the handle is open. With a valid one this does not fail.
        let _ = unsafe { SetEvent(*self.0) };
    }

    /// Waits so long. True, and at once, when it is to stop.
    pub fn wait(&self, at_most: Duration) -> bool {
        let end = Some(Instant::now() + at_most);
        !matches!(wait(&[*self.0], end), Err(Cut::Late))
    }
}

impl Server {
    /// `sddl` is `rights()`, except in tests.
    pub fn open(name: &str, sddl: &str) -> Result<Server, NoServer> {
        let name = wide(name);
        let sd = Sd::parse(sddl).ok_or(NoServer::Failed)?;
        // SAFETY: the name ends in a NUL, `sd` outlives the call, and each handle is closed once.
        unsafe {
            let event = new_event().ok_or(NoServer::Failed)?;
            let pipe = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                (PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED).0,
                PIPE_REJECT_REMOTE_CLIENTS, // and bytes, blocking
                1,
                (MAX_ANSWER + 4) as u32,
                (MAX_REQUEST + 4) as u32,
                0,
                &sd.attributes(),
            );
            if pipe.is_invalid() {
                // A pipe of this name can be there without any right for us, so its presence is
                // asked for by waiting for it, which needs none.
                let free = !WaitNamedPipeW(PCWSTR(name.as_ptr()), 1).as_bool()
                    && last_error_is(ERROR_FILE_NOT_FOUND);
                return Err(if free {
                    NoServer::Failed
                } else {
                    NoServer::Taken
                });
            }
            Ok(Server {
                pipe: Owned::new(pipe),
                event,
                known: Known::default(),
            })
        }
    }

    /// The next connection of a translator of ours in our session; others are cut off at once.
    /// `None` when `stop` is set, which also ends every step of the connection.
    pub fn next(&mut self, stop: HANDLE) -> Option<Conn<'_>> {
        let this: &Server = self;
        loop {
            let came = transfer(*this.pipe, *this.event, Some(stop), None, |o| {
                // SAFETY: `transfer` keeps `o` until Windows is done with it.
                unsafe { ConnectNamedPipe(*this.pipe, o) }.ok()
            });
            let client = match came {
                // Before the process is opened: a later one has only the ID of the one that came.
                Ok(_) => this.client(now()),
                Err(Cut::Stop) => return None,
                Err(Cut::Gone) => None,
                Err(Cut::Late | Cut::Failed) => {
                    // Whatever it is, it must not become a loop without a pause.
                    let end = Instant::now() + Duration::from_millis(100);
                    if !matches!(wait(&[stop], Some(end)), Err(Cut::Late)) {
                        return None;
                    }
                    None
                }
            };
            if let Some(client) = client {
                return Some(Conn {
                    server: this,
                    stop,
                    client,
                });
            }
            this.hang_up();
        }
    }

    /// The process that connected before `now`, if it is a translator of ours.
    fn client(&self, now: i64) -> Option<Process> {
        let mut pid = 0;
        // SAFETY: the pipe is open and `pid` a local.
        unsafe { GetNamedPipeClientProcessId(*self.pipe, &mut pid) }
            .ok()
            .ok()?;
        let client = Process::open(pid)?;
        let path = client.path()?;
        let ours = path.eq_ignore_ascii_case(setup::EXE)
            || own_path().is_some_and(|own| own.eq_ignore_ascii_case(&path));
        let here = session(pid)? == session(std::process::id())?;
        (client.key.start <= now && ours && here).then_some(client)
    }

    fn hang_up(&self) {
        // SAFETY: the pipe is open. What was not read is lost, which is meant.
        let _ = unsafe { DisconnectNamedPipe(*self.pipe) };
    }
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        self.server.hang_up();
    }
}

impl Conn<'_> {
    /// The request, if a whole one comes in 2 seconds. At most `MAX_REQUEST` bytes.
    pub fn read(&self) -> Option<Vec<u8>> {
        let end = Instant::now() + READ;
        let (pipe, event) = (*self.server.pipe, *self.server.event);
        receive(pipe, event, Some(self.stop), end, MAX_REQUEST).ok()
    }

    /// Sends the answer and waits until the client hangs up, at most 2 seconds for both. False if
    /// it did not.
    pub fn write(self, bytes: &[u8]) -> bool {
        let end = Instant::now() + WRITE;
        let (pipe, event, stop) = (*self.server.pipe, *self.server.event, Some(self.stop));
        // Hanging up first would take the answer from a client that has not read it yet.
        send(pipe, event, stop, end, bytes).is_ok()
            && matches!(read_some(pipe, event, stop, end, &mut [0]), Err(Cut::Gone))
    }

    /// The program that started the translator, past up to two `cmd.exe` of Windows. `None` if it
    /// has ended, or if it is not certain which file it is or what is in it.
    ///
    /// Only after the key was right: the first time, this reads the whole program file. That takes
    /// at most 10 seconds here; a slower one goes on in its own thread for the next request.
    ///
    /// A program can name another one as the parent of what it starts, so this is no proof against
    /// a program that lies. See the plan.
    pub fn caller(&self) -> Option<Caller> {
        let caller = asker(Snapshot::default().take().ok()?, self.client.key)?;
        let key = caller.key;
        if let Some(known) = self.known(key) {
            return Some(known);
        }
        // Each check has a copy of this, and the server the first.
        let known = self.server.known.clone();
        if Arc::strong_count(&known) > MAX_CHECKS + 1 {
            return None;
        }
        let check = std::thread::Builder::new()
            .name("ai caller".into())
            .spawn(move || {
                let Some(found) = identify(&caller) else {
                    return;
                };
                let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
                if known.len() >= MAX_KNOWN {
                    known.remove(0);
                }
                known.push((key, found));
            })
            .ok()?;
        let handles = [self.stop, HANDLE(check.as_raw_handle())];
        wait(&handles, Some(Instant::now() + CHECK)).ok()?;
        self.known(key)
    }

    fn known(&self, key: ProcKey) -> Option<Caller> {
        let known = self.server.known.lock();
        let known = known.unwrap_or_else(PoisonError::into_inner);
        known.iter().find(|k| k.0 == key).map(|k| k.1.clone())
    }
}

/// One request and its answer, for the translator. If there is a server of ours but no answer of
/// it, the answer says so: `Busy` while it has others to answer, else `Failed`.
pub fn ask(name: &str, bytes: &[u8]) -> Result<Vec<u8>, Absent> {
    talk(name, bytes, Who::Admins, ASK)
}

/// Sends nothing before it is certain that `owner` owns the pipe. Only a program with administrator
/// rights can make Administrators the owner.
pub(super) fn talk(
    name: &str,
    bytes: &[u8],
    owner: Who,
    limit: Duration,
) -> Result<Vec<u8>, Absent> {
    let end = Instant::now() + limit;
    let name = wide(name);
    let name = PCWSTR(name.as_ptr());
    let pipe = loop {
        // Whoever has the pipe may ask who we are, but not act as us.
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        // SAFETY: the name ends in a NUL; the handle is closed once.
        let opened = unsafe {
            CreateFileW(
                name,
                CLIENT,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
            .map(|h| Owned::new(h))
        };
        match opened {
            Ok(pipe) => break pipe,
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                let left = end.saturating_duration_since(Instant::now()).as_millis() as u32;
                if left == 0 {
                    return Ok(encode_answer(Status::Busy, ""));
                }
                // SAFETY: as above. If it fails, the next try to open says why.
                if !unsafe { WaitNamedPipeW(name, left) }.as_bool() {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Err(_) => return Err(absent()),
        }
    };
    if describe_handle(*pipe, SE_KERNEL_OBJECT).is_none_or(|d| d.owner != owner) {
        return Err(absent());
    }
    let answer = new_event().ok_or(Cut::Failed).and_then(|event| {
        send(*pipe, *event, None, end, bytes)?;
        receive(*pipe, *event, None, end, MAX_ANSWER)
    });
    drop(pipe); // or the name would stay as long as we have it
    match answer {
        Ok(answer) => Ok(answer),
        // The question came just as the access was switched off or the program ended.
        Err(Cut::Gone) if vanishes(name) => Err(absent()),
        Err(_) => Ok(encode_answer(Status::Failed, "")),
    }
}

/// Whether the server that has just hung up also takes its pipe away, within a second. One that goes
/// on listens again at once.
fn vanishes(name: PCWSTR) -> bool {
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        // SAFETY: `talk` keeps the name, which ends in a NUL.
        if unsafe { WaitNamedPipeW(name, 50) }.as_bool() {
            return false;
        }
        if last_error_is(ERROR_FILE_NOT_FOUND) {
            return true;
        }
    }
    false
}

/// Why a transfer did not happen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    Stop,
    Late,
    /// The other end has hung up, or sends what is no message.
    Gone,
    Failed,
}

fn send(
    pipe: HANDLE,
    event: HANDLE,
    stop: Option<HANDLE>,
    end: Instant,
    bytes: &[u8],
) -> Result<(), Cut> {
    let len = u32::try_from(bytes.len()).map_err(|_| Cut::Failed)?;
    let all = [&len.to_le_bytes(), bytes].concat();
    let sent = transfer(pipe, event, stop, Some(end), |o| {
        // SAFETY: `transfer` returns only when Windows is done with `o` and `all`.
        unsafe { WriteFile(pipe, Some(&all), None, Some(o)) }
    })?;
    (sent as usize == all.len())
        .then_some(())
        .ok_or(Cut::Failed)
}

fn receive(
    pipe: HANDLE,
    event: HANDLE,
    stop: Option<HANDLE>,
    end: Instant,
    max: usize,
) -> Result<Vec<u8>, Cut> {
    let fill = |buf: &mut [u8]| {
        let mut at = 0;
        while let Some(rest) = buf.get_mut(at..).filter(|r| !r.is_empty()) {
            match read_some(pipe, event, stop, end, rest)? {
                // Somebody wrote nothing, which could go on forever.
                0 => return Err(Cut::Gone),
                n => at += n as usize,
            }
        }
        Ok(())
    };
    let mut len = [0; 4];
    fill(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(Cut::Gone);
    }
    let mut bytes = vec![0; len];
    fill(&mut bytes)?;
    Ok(bytes)
}

/// Reads what is there, or waits for something.
fn read_some(
    pipe: HANDLE,
    event: HANDLE,
    stop: Option<HANDLE>,
    end: Instant,
    buf: &mut [u8],
) -> Result<u32, Cut> {
    transfer(pipe, event, stop, Some(end), |o| {
        // SAFETY: `transfer` returns only when Windows is done with `o` and `buf`.
        unsafe { ReadFile(pipe, Some(buf), None, Some(o)) }
    })
}

/// Starts one overlapped call and waits for it. When this returns, the call has ended, one way or
/// the other: Windows writes to its memory no more. Returns the number of bytes.
fn transfer(
    pipe: HANDLE,
    event: HANDLE,
    stop: Option<HANDLE>,
    end: Option<Instant>,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> Result<u32, Cut> {
    let why = |e: windows::core::Error| {
        let gone = [ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED];
        if gone.iter().any(|g| g.to_hresult() == e.code()) {
            Cut::Gone
        } else {
            Cut::Failed
        }
    };
    let mut o = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };
    let o = &raw mut o;
    match start(o) {
        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return Ok(0),
        Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Err(why(e)),
        _ => {}
    }
    let waited = match stop {
        Some(stop) => wait(&[stop, event], end),
        None => wait(&[event], end),
    };
    let mut n = 0;
    // SAFETY: the call that uses `o` was started on this pipe. A pipe call can always be cancelled,
    // so the last wait is short.
    let done = unsafe {
        if waited.is_err() {
            let _ = CancelIoEx(pipe, Some(o));
        }
        GetOverlappedResult(pipe, o, &mut n, true)
    };
    waited?;
    done.map(|()| n).map_err(why)
}

/// Waits for the last handle. The one before it, if there is one, is `stop`, and goes first.
fn wait(handles: &[HANDLE], end: Option<Instant>) -> Result<(), Cut> {
    let ms = end.map_or(u32::MAX, |end| {
        // Rounded up, or the last part of a millisecond would be spent in a loop.
        let left = end.saturating_duration_since(Instant::now()).as_micros();
        left.div_ceil(1000).min(u32::MAX as u128 - 1) as u32
    });
    // SAFETY: the handles are open.
    let woke = unsafe { WaitForMultipleObjects(handles, false, ms) };
    if woke == WAIT_TIMEOUT {
        Err(Cut::Late)
    } else if woke.0 == WAIT_OBJECT_0.0 + handles.len() as u32 - 1 {
        Ok(())
    } else if woke == WAIT_OBJECT_0 {
        Err(Cut::Stop)
    } else {
        Err(Cut::Failed)
    }
}

fn new_event() -> Option<Owned<HANDLE>> {
    // SAFETY: plain call; the handle is closed once.
    unsafe { Some(Owned::new(CreateEventW(None, true, false, None).ok()?)) }
}

fn last_error_is(e: WIN32_ERROR) -> bool {
    // SAFETY: plain call.
    unsafe { GetLastError() == e }
}

/// The clock that start times of processes are read from.
fn now() -> i64 {
    // SAFETY: plain call.
    ticks(unsafe { GetSystemTimeAsFileTime() })
}

fn ticks(t: FILETIME) -> i64 {
    (i64::from(t.dwHighDateTime) << 32) | i64::from(t.dwLowDateTime)
}

fn session(pid: u32) -> Option<u32> {
    let mut id = 0;
    // SAFETY: `id` is a local.
    unsafe { ProcessIdToSessionId(pid, &mut id) }.ok()?;
    Some(id)
}

/// An open process. While it is held, no other gets its ID.
struct Process {
    h: Owned<HANDLE>,
    key: ProcKey,
}

// SAFETY: a process handle is a number valid in every thread.
unsafe impl Send for Process {}

impl Process {
    fn open(pid: u32) -> Option<Process> {
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        // SAFETY: the handle is closed once; the times are locals.
        let h = unsafe {
            let h = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
            GetProcessTimes(*h, created, exited, kernel, user).ok()?;
            h
        };
        let start = ticks(t[0]);
        Some(Process {
            h,
            key: ProcKey { pid, start },
        })
    }

    /// Where its file is now, also after a rename.
    fn path(&self) -> Option<String> {
        path_of(*self.h)
    }
}

fn own_path() -> Option<String> {
    // SAFETY: plain call; the result needs no closing.
    path_of(unsafe { GetCurrentProcess() })
}

fn path_of(process: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    let to = PWSTR(buf.as_mut_ptr());
    // SAFETY: `len` is the size of `buf`.
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, to, &mut len) }.ok()?;
    let text = String::from_utf16_lossy(buf.get(..len as usize)?);
    (!text.is_empty()).then_some(text)
}

/// The program that started `child`, past `cmd.exe`: one of those says nothing about who asks, so
/// it is never the answer.
fn asker(all: &[ProcRaw], mut child: ProcKey) -> Option<Process> {
    for _ in 0..=MAX_SHELLS {
        let key = parent(all, child)?;
        let process = Process::open(key.pid).filter(|p| p.key == key)?;
        if !is_shell(&process.path()?) {
            return Some(process);
        }
        child = key;
    }
    None
}

/// The parent of a process, if it still runs. The ID may belong to a newer process by now, which
/// is not the parent. Start times come from a coarse clock, so those of the two can be equal.
fn parent(all: &[ProcRaw], child: ProcKey) -> Option<ProcKey> {
    let pid = all.iter().find(|p| p.key == child)?.parent;
    let parent = all.iter().find(|p| p.key.pid == pid)?.key;
    (parent != child && parent.start <= child.start).then_some(parent)
}

/// The command prompt of Windows, 64 or 32 bits.
fn is_shell(path: &str) -> bool {
    let (mut own, mut wow) = ([0u16; 260], [0u16; 260]);
    // SAFETY: plain calls, which get the size with the buffer.
    let lens = unsafe {
        [
            GetSystemDirectoryW(Some(&mut own)),
            GetSystemWow64DirectoryW(Some(&mut wow)),
        ]
    };
    [own, wow].iter().zip(lens).any(|(dir, len)| {
        let dir = dir.get(..len as usize).map(String::from_utf16_lossy);
        dir.is_some_and(|d| !d.is_empty() && path.eq_ignore_ascii_case(&format!(r"{d}\cmd.exe")))
    })
}

/// What the file of a running program is. The user can write to most of them, so another file
/// could take the place of this one while we look: a program could borrow a signature that way.
fn identify(program: &Process) -> Option<Caller> {
    identify_at(program, &program.path()?)
}

/// `path` is where the program was a moment ago.
fn identify_at(program: &Process, path: &str) -> Option<Caller> {
    // On a drive: a server of somebody's choice is not asked.
    if path.as_bytes().get(1..3) != Some(br":\".as_slice()) {
        return None;
    }
    // While this is open, nobody can write to the file, or rename it or a folder above it. The
    // user can hold an oplock on it, for which an ordinary open would wait for ever, and we could
    // not even be ended; this one fails.
    let (file, _) = open::local(path, FILE_SHARE_READ.0).ok()?;
    let md = file.metadata().ok()?;
    if !md.is_file() || md.len() > MAX_PROGRAM {
        return None;
    }
    // What was opened must lie at the path itself and not behind a link on the way, and the program
    // must still be there now that nothing can move.
    let real = single::real_path(HANDLE(file.as_raw_handle()))?;
    let real = real.to_str()?;
    if !long_path(path)?.eq_ignore_ascii_case(real) || program.path()? != path {
        return None;
    }
    let facts = facts::read(real);
    Some(Caller {
        path: real.to_string(),
        signer: (facts.sign == Sign::Valid && !facts.signer.is_empty()).then_some(facts.signer),
        sha256: Some(facts.sha256?),
    })
}

/// Without short names like `PROGRA~1`. Links stay as they are.
fn long_path(path: &str) -> Option<String> {
    let path = wide(path);
    let mut buf = vec![0u16; 32768];
    // SAFETY: the path ends in a NUL, and the length of the buffer is passed with it.
    let n = unsafe { GetLongPathNameW(PCWSTR(path.as_ptr()), Some(&mut buf)) } as usize;
    let text = buf.get(..n).filter(|t| !t.is_empty())?;
    Some(String::from_utf16_lossy(text))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::thread::{self, sleep, JoinHandle};

    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, E_ACCESSDENIED, GENERIC_READ, GENERIC_WRITE,
    };
    use windows::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, DuplicateTokenEx, ImpersonateLoggedOnUser,
        RevertToSelf, SecurityImpersonation, SetTokenInformation, TokenImpersonation,
        TokenIntegrityLevel, WinLowLabelSid, WinNetworkSid, PSID, SID_AND_ATTRIBUTES,
        TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY,
    };
    use windows::Win32::Storage::FileSystem::{DELETE, READ_CONTROL, WRITE_DAC, WRITE_OWNER};
    use windows::Win32::System::Threading::{GetProcessHandleCount, CREATE_NO_WINDOW};

    use crate::open::open_sharing;
    use crate::open::tests::{hold as try_hold, junction, Held};
    use crate::single::tests::{run_child_unelevated, CHILD_VAR};
    use crate::single::{is_elevated, own_token, user_sid, Desc};

    const CHILD: &str = "ai::pipe::tests::child";
    const MS: fn(u64) -> Duration = Duration::from_millis;

    pub(in crate::ai) fn new_name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\TaskControl.Test.{}.{n}", std::process::id())
    }

    /// This process came over the network, as a build machine's may have.
    pub(in crate::ai) fn from_network() -> bool {
        let (mut sid, mut yes) = ([0u32; 17], BOOL(0));
        let mut len = size_of_val(&sid) as u32;
        let to = PSID(sid.as_mut_ptr() as _);
        unsafe {
            CreateWellKnownSid(WinNetworkSid, None, Some(to), &mut len).unwrap();
            CheckTokenMembership(None, to, &mut yes).unwrap();
        }
        yes.as_bool()
    }

    /// The real rules, but owned by the user, which needs no administrator rights.
    pub(in crate::ai) fn test_rights() -> String {
        let user = user_sid().unwrap();
        let rules = rules(&user);
        let rules = if from_network() {
            rules.replace("(D;;GA;;;NU)", "")
        } else {
            rules
        };
        format!("O:{user}{rules}")
    }

    /// A server in its own thread, until it is stopped.
    struct Running {
        name: String,
        stop: Arc<Stop>,
        thread: Option<JoinHandle<()>>,
    }
    impl Running {
        fn new(sddl: &str, mut each: impl FnMut(Conn) + Send + 'static) -> Running {
            let (name, stop) = (new_name(), Stop::new().unwrap());
            let mut server = Server::open(&name, sddl).unwrap();
            let until = stop.clone();
            let thread = thread::spawn(move || {
                while let Some(conn) = server.next(until.handle()) {
                    each(conn);
                }
            });
            Running {
                name,
                stop,
                thread: Some(thread),
            }
        }
        /// Answers with the request.
        fn echo(sddl: &str) -> Running {
            Running::new(sddl, |conn| {
                if let Some(bytes) = conn.read() {
                    conn.write(&bytes);
                }
            })
        }
        /// How long the thread took to end.
        fn end(mut self) -> Duration {
            let began = Instant::now();
            self.stop.set();
            self.thread.take().unwrap().join().unwrap();
            began.elapsed()
        }
        fn works(&self) {
            assert_eq!(say(&self.name, b"hello").unwrap(), b"hello");
        }
    }

    /// `ask`, for a pipe that the user owns.
    fn say(name: &str, bytes: &[u8]) -> Result<Vec<u8>, Absent> {
        talk(name, bytes, Who::Other, Duration::from_secs(20))
    }

    fn open(name: &str, access: u32) -> windows::core::Result<Owned<HANDLE>> {
        let name = wide(name);
        let name = PCWSTR(name.as_ptr());
        loop {
            let flags = FILE_FLAG_OVERLAPPED;
            let h = unsafe {
                CreateFileW(
                    name,
                    access,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    flags,
                    None,
                )
            };
            match h {
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => unsafe {
                    let _ = WaitNamedPipeW(name, 5000);
                },
                h => return h.map(|h| unsafe { Owned::new(h) }),
            }
        }
    }

    /// A client that does as it likes.
    struct Raw(Owned<HANDLE>, Owned<HANDLE>);
    impl Raw {
        fn new(name: &str) -> Raw {
            Raw(open(name, CLIENT).unwrap(), new_event().unwrap())
        }
        fn put(&self, bytes: &[u8]) -> bool {
            let end = Some(Instant::now() + Duration::from_secs(5));
            transfer(*self.0, *self.1, None, end, |o| unsafe {
                WriteFile(*self.0, Some(bytes), None, Some(o))
            })
            .is_ok()
        }
        /// Until the server hangs up.
        fn cut_off(&self) -> bool {
            let end = Instant::now() + Duration::from_secs(5);
            read_some(*self.0, *self.1, None, end, &mut [0; 9]) == Err(Cut::Gone)
        }
    }

    fn denied(name: &str, access: u32) -> bool {
        matches!(open(name, access), Err(e) if e.code() == E_ACCESSDENIED)
    }

    /// Runs `f` in this thread with our own rights at low integrity.
    fn at_low_integrity<T>(f: impl FnOnce() -> T) -> T {
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ADJUST_DEFAULT;
        let token = own_token(TOKEN_DUPLICATE | TOKEN_QUERY).unwrap();
        let (mut sid, mut low) = ([0u32; 17], HANDLE::default());
        let mut len = size_of_val(&sid) as u32;
        let to = PSID(sid.as_mut_ptr() as _);
        unsafe {
            let (level, kind) = (SecurityImpersonation, TokenImpersonation);
            DuplicateTokenEx(*token, access, None, level, kind, &mut low).unwrap();
            let low = Owned::new(low);
            CreateWellKnownSid(WinLowLabelSid, None, Some(to), &mut len).unwrap();
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: to,
                    Attributes: 0x20, // SE_GROUP_INTEGRITY
                },
            };
            let size = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + len;
            SetTokenInformation(*low, TokenIntegrityLevel, &raw const label as _, size).unwrap();
            ImpersonateLoggedOnUser(*low).unwrap();
            let out = f();
            RevertToSelf().unwrap();
            out
        }
    }

    /// The error of a program that makes a second pipe of this name, as many as there may be.
    fn second_instance(name: &str) -> WIN32_ERROR {
        let name = wide(name);
        unsafe {
            let second = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                (PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED).0,
                0,
                255,
                512,
                512,
                0,
                std::ptr::null(),
            );
            let error = GetLastError();
            assert!(second.is_invalid());
            error
        }
    }

    /// What a program without administrator rights can do with the pipe.
    fn check_rights(name: &str, owner: Who) {
        let pipe = open(name, CLIENT).unwrap();
        let desc = describe_handle(*pipe, SE_KERNEL_OBJECT).unwrap();
        assert_eq!(desc.owner, owner);
        drop(pipe);
        for more in [0x100, DELETE.0, WRITE_OWNER.0] {
            assert!(denied(name, CLIENT | more), "{more:#x}");
        }
        assert!(denied(name, (GENERIC_READ | GENERIC_WRITE).0));
        // Whoever owns the pipe, as only the test pipe is the user's, may always change its rules.
        assert_eq!(denied(name, WRITE_DAC.0), owner == Who::Admins);
        assert_eq!(second_instance(name), ERROR_ACCESS_DENIED);
        at_low_integrity(|| {
            for access in [CLIENT, 1, 2, READ_CONTROL.0] {
                assert!(denied(name, access), "{access:#x} at low integrity");
            }
        });
    }

    #[test]
    fn rights_are_as_planned() {
        let user = user_sid().unwrap();
        let text = rights().unwrap();
        assert_eq!(
            text,
            format!("O:BAD:P(D;;GA;;;NU)(A;;FA;;;BA)(A;;0x12008b;;;{user})S:(ML;;NWNRNX;;;ME)")
        );
        let want = Desc {
            owner: Who::Admins,
            protected: true,
            // 1 is a deny rule, whose mask and name `describe` does not give.
            rules: Some(vec![
                (1, 0, Who::Other),
                (single::RULE_ALLOW, 0x1f01ff, Who::Admins),
                (single::RULE_ALLOW, 0x12008b, Who::Other),
            ]),
        };
        assert_eq!(Sd::parse(&text).unwrap().describe(), Some(want));
        // The created pipe has them, and not something Windows made of them.
        let sddl = test_rights();
        let name = new_name();
        let server = Server::open(&name, &sddl).unwrap();
        let got = describe_handle(*server.pipe, SE_KERNEL_OBJECT);
        assert_eq!(got, Sd::parse(&sddl).unwrap().describe());
    }

    #[test]
    fn a_normal_program_gets_what_it_needs_and_no_more() {
        let server = Running::echo(&test_rights());
        if !is_elevated() {
            check_rights(&server.name, Who::Other);
        }
        server.works();
        // It is `FILE_CREATE_PIPE_INSTANCE` that is missing: with all rights but this one it is
        // still refused, and with it only the number stands in the way.
        if !is_elevated() {
            for (mask, error) in [
                ("0x1f01fb", ERROR_ACCESS_DENIED),
                ("0x1f01ff", ERROR_PIPE_BUSY),
            ] {
                let other = Running::echo(&test_rights().replace("0x12008b", mask));
                assert_eq!(second_instance(&other.name), error);
                other.end();
            }
        }
        // The way of a program on another PC, which leads back here.
        let far = server.name.replace(r"\\.\", r"\\127.0.0.1\");
        assert!(open(&far, CLIENT).is_err());
        server.works();
        server.end();
    }

    #[test]
    fn one_server_for_a_name() {
        let (name, sddl) = (new_name(), test_rights());
        let first = Server::open(&name, &sddl).unwrap();
        assert_eq!(Server::open(&name, &sddl).err(), Some(NoServer::Taken));
        assert_eq!(Server::open(&name, "D:P").err(), Some(NoServer::Taken));
        drop(first);
        assert_eq!(Server::open(&name, "no").err(), Some(NoServer::Failed));
        if !is_elevated() {
            // Only an administrator can give the pipe to Administrators.
            let real = rights().unwrap();
            assert_eq!(Server::open(&name, &real).err(), Some(NoServer::Failed));
        }
        assert!(Server::open(&name, &sddl).is_ok());
    }

    #[test]
    fn every_size_arrives() {
        let sddl = test_rights();
        let echo = Running::echo(&sddl);
        for len in [0, 1, 5, 4096, MAX_REQUEST] {
            let bytes: Vec<u8> = (0..len).map(|i| i as u8).collect();
            assert_eq!(say(&echo.name, &bytes).unwrap(), bytes);
        }
        let failed = encode_answer(Status::Failed, "");
        assert_eq!(say(&echo.name, &[0; MAX_REQUEST + 1]).unwrap(), failed);
        echo.works();
        echo.end();
        let (tx, rx) = mpsc::channel();
        let big = Running::new(&sddl, move |conn| {
            conn.read();
            tx.send(conn.write(&[7; MAX_ANSWER])).unwrap();
        });
        assert_eq!(say(&big.name, b"").unwrap(), [7; MAX_ANSWER]);
        assert!(rx.recv().unwrap());
        big.end();
    }

    #[test]
    fn the_translator_tells_only_our_server() {
        assert_eq!(ask(&new_name(), b"secret"), Err(absent()));
        let (tx, rx) = mpsc::channel();
        let server = Running::new(&test_rights(), move |conn| {
            if let Some(bytes) = conn.read() {
                let _ = tx.send(bytes);
            }
        });
        // It is the user's own, as that of any program of the user would be.
        assert_eq!(ask(&server.name, b"secret"), Err(absent()));
        let _ = say(&server.name, b"first");
        assert_eq!(rx.recv().unwrap(), b"first");
        server.end();
    }

    #[test]
    fn a_client_that_is_slow_is_cut_off() {
        let (tx, rx) = mpsc::channel();
        let server = Running::new(&test_rights(), move |conn| {
            let began = Instant::now();
            let read = conn.read();
            let took = began.elapsed();
            let taken = read.as_deref().map(|b| conn.write(b));
            let _ = tx.send((read, took, taken, began.elapsed()));
        });
        let about_2_s = |d: Duration| (MS(1900)..MS(3500)).contains(&d);
        let name = &server.name;

        let silent = Raw::new(name);
        // Nothing, however often, is no message.
        assert!((0..100).all(|_| silent.put(&[])));
        assert!(silent.cut_off());
        let (read, took, ..) = rx.recv().unwrap();
        assert!(read.is_none() && about_2_s(took), "{took:?}");

        // One byte at a time, always in time for the next one.
        let slow = Raw::new(name);
        assert!(slow.put(&[100, 0, 0, 0]));
        while slow.put(&[1]) {
            sleep(MS(300));
        }
        let (read, took, ..) = rx.recv().unwrap();
        assert!(read.is_none() && about_2_s(took), "{took:?}");

        // Asks and never reads.
        let deaf = Raw::new(name);
        assert!(deaf.put(&[1, 0, 0, 0, 9]));
        let (read, _, taken, took) = rx.recv().unwrap();
        assert_eq!((read, taken), (Some(vec![9]), Some(false)));
        assert!(about_2_s(took), "{took:?}");

        // These are known to be wrong at once.
        for bytes in [[255; 4], [1, 32, 0, 0]] {
            let wrong = Raw::new(name);
            assert!(wrong.put(&bytes));
            let (read, took, ..) = rx.recv().unwrap();
            assert!(read.is_none() && took < MS(1000), "{bytes:?} {took:?}");
        }
        assert_eq!(say(name, b"hello").unwrap(), b"hello");
        server.end();
    }

    #[test]
    fn a_question_during_the_switch_off_hears_that_nobody_is_there() {
        for goes in [true, false] {
            let name = new_name();
            let mut server = Server::open(&name, &test_rights()).unwrap();
            let theirs = name.clone();
            let asks = thread::spawn(move || {
                let first = say(&theirs, b"x");
                if !goes {
                    let _ = say(&theirs, b"y"); // so that `next` below ends
                }
                first
            });
            let stop = Stop::new().unwrap();
            // The first one hangs up without an answer.
            let conn = server.next(stop.handle()).unwrap();
            conn.read().unwrap();
            drop(conn);
            if goes {
                sleep(MS(200));
            } else {
                drop(server.next(stop.handle()));
            }
            drop(server);
            let failed = Ok(encode_answer(Status::Failed, ""));
            let heard = asks.join().unwrap();
            assert!(if goes {
                heard.is_err()
            } else {
                heard == failed
            });
        }
    }

    #[test]
    fn others_wait_or_hear_that_it_is_busy() {
        let server = Running::new(&test_rights(), |conn| {
            let bytes = conn.read().unwrap_or_default();
            sleep(MS(600));
            conn.write(&bytes);
        });
        let name = server.name.clone();
        let first = thread::spawn(move || say(&name, b"first"));
        sleep(MS(200));
        let busy = talk(&server.name, b"x", Who::Other, MS(100));
        assert_eq!(busy, Ok(encode_answer(Status::Busy, "")));
        assert_eq!(say(&server.name, b"second").unwrap(), b"second");
        assert_eq!(first.join().unwrap().unwrap(), b"first");
        // A server that is there and says nothing in time.
        let failed = talk(&server.name, b"x", Who::Other, MS(300));
        assert_eq!(failed, Ok(encode_answer(Status::Failed, "")));
        server.end();
    }

    #[test]
    fn stop_ends_every_step() {
        let sddl = test_rights();
        let soon = |what: &str, took: Duration| {
            println!("stop while {what}: {took:?}");
            assert!(took < MS(400), "{what}: {took:?}");
        };
        let server = Running::echo(&sddl);
        sleep(MS(50));
        soon("waiting", server.end());

        let server = Running::echo(&sddl);
        let _silent = Raw::new(&server.name);
        sleep(MS(50));
        soon("reading", server.end());

        let server = Running::echo(&sddl);
        let deaf = Raw::new(&server.name);
        assert!(deaf.put(&[0; 4]));
        sleep(MS(50));
        soon("writing", server.end());

        // Our own file is read for this, which takes longer than nothing.
        let (tx, rx) = mpsc::channel();
        let server = Running::new(&sddl, move |conn| {
            tx.send(()).unwrap();
            assert_eq!(conn.caller(), None);
        });
        // The file of the program that asks takes longer than this to read.
        let dir = temp("large");
        let copy = dir.join("copy.exe");
        std::fs::copy(exe(), &copy).unwrap();
        let grow = std::fs::OpenOptions::new().write(true).open(&copy);
        grow.unwrap().set_len(MAX_PROGRAM).unwrap();
        let child = spawner(&copy, &server.name);
        assert!(rx.recv_timeout(Duration::from_secs(20)).is_ok());
        sleep(MS(100));
        soon("checking", server.end());
        finish(child);
        // The check goes on by itself for a while and has the file open.
        while std::fs::remove_file(&copy).is_err() {
            sleep(MS(50));
        }
        std::fs::remove_dir(&dir).unwrap();

        // Set before, and never a server that waits for good.
        let mut server = Server::open(&new_name(), &sddl).unwrap();
        let stop = Stop::new().unwrap();
        stop.set();
        assert!(server.next(stop.handle()).is_none());
        assert!(server.next(HANDLE::default()).is_none());
    }

    /// An empty folder of this test.
    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("taskcontrol-pipe-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Somebody waits for the file.
    fn broken(held: &Held) -> bool {
        wait(&[*held.1], Some(Instant::now())).is_ok()
    }

    fn child_command(exe: &Path, job: &str) -> Command {
        let mut c = Command::new(exe);
        c.args(["--exact", CHILD, "--ignored", "--nocapture"])
            .env(CHILD_VAR, job)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        c
    }

    fn exe() -> PathBuf {
        std::env::current_exe().unwrap()
    }

    /// A process that asks once. `want` is what it must get.
    fn translator(name: &str, want: &str) -> Child {
        child_command(&exe(), &format!("{want}|{name}"))
            .spawn()
            .unwrap()
    }

    /// `program`, which is a copy of us, starts a translator.
    fn spawner(program: &Path, name: &str) -> Child {
        let job = format!("spawn|{}|{name}", exe().display());
        child_command(program, &job).spawn().unwrap()
    }

    fn finish(mut child: Child) {
        assert!(child.wait().unwrap().success());
    }

    /// Not a test of its own: what the child processes do. Does nothing when run directly.
    #[test]
    #[ignore = "helper run by the other tests in a child process"]
    #[allow(clippy::zombie_processes)] // One is left behind on purpose.
    fn child() {
        let Ok(job) = std::env::var(CHILD_VAR) else {
            return;
        };
        let (mode, name) = job.split_once('|').unwrap();
        let failed = Ok(encode_answer(Status::Failed, ""));
        match mode {
            "echo" => assert_eq!(say(name, b"hello").unwrap(), b"hello"),
            // The server hangs up without an answer, or is gone already.
            "gone" => assert!([failed, Err(absent())].contains(&say(name, b"hello"))),
            "leave" => drop(translator(name, "late").id()),
            "late" => {
                sleep(MS(1500));
                let _ = say(name, b"hello");
            }
            "spawn" => {
                let (exe, name) = name.split_once('|').unwrap();
                let mut c = child_command(exe.as_ref(), &format!("late|{name}"));
                finish(c.spawn().unwrap());
            }
            "handles" => handles(),
            // Without administrator rights, at the real pipe.
            "real" => {
                assert!(!is_elevated());
                if from_network() {
                    println!("this machine works over the network: the pipe must be closed to it");
                    assert!(denied(name, CLIENT));
                    return;
                }
                check_rights(name, Who::Admins);
                assert_eq!(ask(name, b"hello").unwrap(), b"hello");
            }
            other => panic!("unknown mode {other}"),
        }
    }

    /// The server's side of `caller`: one answer for each connection.
    fn callers() -> (Running, mpsc::Receiver<Option<Caller>>) {
        let (tx, rx) = mpsc::channel();
        let server = Running::new(&test_rights(), move |conn| {
            let bytes = conn.read().unwrap_or_default();
            let _ = tx.send(conn.caller());
            conn.write(&bytes);
        });
        (server, rx)
    }

    #[test]
    fn the_caller_is_the_parent_past_a_shell() {
        let (server, rx) = callers();
        let us = |c: Option<Caller>| {
            let c = c.expect("the caller is known");
            assert!(c.path.eq_ignore_ascii_case(exe().to_str().unwrap()));
            assert_eq!(c.signer, None);
            assert_eq!(c.sha256, facts::read(&c.path).sha256);
            assert!(c.sha256.is_some());
        };
        finish(translator(&server.name, "echo"));
        us(rx.recv().unwrap());

        let windows = std::env::var("SystemRoot").unwrap();
        for (dir, shells) in [
            ("System32", 1),
            ("SysWOW64", 1),
            ("System32", 2),
            ("System32", 3),
        ] {
            let cmd = format!(r"{windows}\{dir}\cmd.exe");
            // With /s, each one takes the outer quotes away and leaves those inside.
            let mut line = format!("\"{}\" --exact {CHILD} --ignored", exe().display());
            for _ in 1..shells {
                line = format!("{cmd} /d /s /c \"{line}\"");
            }
            let line = format!("/d /s /c \"{line}\"");
            let child = Command::new(&cmd)
                .raw_arg(line)
                .env(CHILD_VAR, format!("echo|{}", server.name))
                .creation_flags(CREATE_NO_WINDOW.0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            finish(child);
            let got = rx.recv().unwrap();
            if shells > MAX_SHELLS {
                assert_eq!(got, None, "{shells} shells");
            } else {
                us(got);
            }
        }
        server.end();
    }

    #[test]
    fn a_parent_that_has_ended_is_no_caller() {
        let (server, rx) = callers();
        finish(translator(&server.name, "leave"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), None);
        server.end();
    }

    #[test]
    fn a_copy_of_us_elsewhere_is_no_translator() {
        let (server, rx) = callers();
        let dir = temp("copy");
        let copy = dir.join("copy.exe");
        std::fs::copy(exe(), &copy).unwrap();
        let mut child = child_command(&copy, &format!("gone|{}", server.name))
            .spawn()
            .unwrap();
        let ok = child.wait().unwrap().success();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok);
        assert!(rx.try_recv().is_err());
        server.end();
    }

    #[test]
    fn a_process_id_that_was_used_again_is_no_parent() {
        let p = |pid, start, parent| ProcRaw {
            key: ProcKey { pid, start },
            parent,
            image: String::new(),
            cpu_100ns: 0,
            mem_kb: 0,
            read: None,
            write: None,
            threads: 1,
            handles: 1,
            base_priority: 8,
        };
        let child = ProcKey { pid: 8, start: 50 };
        let of = |start| parent(&[p(4, start, 0), p(8, 50, 4)], child);
        assert_eq!(of(49), Some(ProcKey { pid: 4, start: 49 }));
        assert!(of(50).is_some());
        assert_eq!(of(51), None);
        // The translator itself is another one by now, has no parent, or is its own.
        assert_eq!(parent(&[p(4, 1, 0), p(8, 51, 4)], child), None);
        assert_eq!(parent(&[p(8, 50, 4)], child), None);
        assert_eq!(parent(&[p(8, 50, 8)], child), None);
        assert_eq!(parent(&[], child), None);
    }

    /// A program cannot pass for another by putting its file where its own was.
    #[test]
    fn a_file_that_is_swapped_is_not_taken_for_the_program() {
        let dir = temp("swap");
        let at = |n: &str| dir.join(n);
        let windows = PathBuf::from(std::env::var("SystemRoot").unwrap());
        std::fs::copy(windows.join(r"System32\ping.exe"), at("a.exe")).unwrap();
        std::fs::copy(windows.join(r"System32\where.exe"), at("good.exe")).unwrap();
        let real = facts::read(at("a.exe").to_str().unwrap()).sha256.unwrap();
        let mut child = Command::new(at("a.exe"))
            .args(["-n", "60", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let program = Process::open(child.id()).unwrap();
        let (before, path) = (identify(&program), program.path().unwrap());
        // Right after we asked where it is.
        std::fs::rename(at("a.exe"), at("b.exe")).unwrap();
        std::fs::rename(at("good.exe"), at("a.exe")).unwrap();
        let swapped = identify_at(&program, &path);
        let after = identify(&program);
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(before.unwrap().sha256, Some(real));
        assert_eq!(swapped, None);
        let after = after.unwrap();
        assert!(after.path.ends_with("b.exe") && after.sha256 == Some(real));
    }

    #[test]
    fn a_running_program_is_identified() {
        // Part of Windows, signed in a catalog.
        let mut child = Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let found = identify(&Process::open(child.id()).unwrap());
        let _ = child.kill();
        let _ = child.wait();
        let found = found.unwrap();
        assert!(found.path.to_lowercase().ends_with(r"\system32\ping.exe"));
        assert!(found.signer.unwrap().contains("Microsoft"));
    }

    /// A program that holds an oplock on its own file would keep any other open waiting for good.
    #[test]
    fn a_file_that_makes_others_wait_is_refused_at_once() {
        let dir = temp("held");
        let file = dir.join("a.exe");
        std::fs::copy(exe(), &file).unwrap();
        let held = try_hold(&file).unwrap();
        let began = Instant::now();
        assert!(open_sharing(&file, false, FILE_SHARE_READ.0).is_err());
        assert!(began.elapsed() < MS(1000));
        assert!(broken(&held), "it was not held");
        drop(held);
        // While we have it, nobody can take one that makes the later opens wait.
        let ours = open_sharing(&file, false, FILE_SHARE_READ.0).unwrap();
        assert!(std::fs::rename(&file, dir.join("b.exe")).is_err());
        assert!(std::fs::rename(&dir, dir.with_extension("moved")).is_err());
        assert!(std::fs::OpenOptions::new().write(true).open(&file).is_err());
        assert!(try_hold(&file).is_none());
        drop(ours);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `nvm` and `scoop` start programs through a link to the version in use.
    #[test]
    fn a_program_started_through_a_link_or_a_short_name() {
        let dir = temp("a long name");
        let there = dir.join("version one");
        std::fs::create_dir(&there).unwrap();
        let windows = PathBuf::from(std::env::var("SystemRoot").unwrap());
        std::fs::copy(windows.join(r"System32\ping.exe"), there.join("a.exe")).unwrap();
        let link = dir.join("link");
        junction(&link, &there);
        for start in [link.join("a.exe"), dir.join(r"VERSIO~1\a.exe")] {
            let child = Command::new(&start)
                .args(["-n", "60", "127.0.0.1"])
                .creation_flags(CREATE_NO_WINDOW.0)
                .stdout(Stdio::null())
                .spawn();
            let Ok(mut child) = child else {
                println!("no short names on this drive");
                continue;
            };
            let program = Process::open(child.id()).unwrap();
            let (path, found) = (program.path(), identify(&program));
            let _ = child.kill();
            let _ = child.wait();
            println!("{path:?} {found:?}");
            assert!(found.is_some(), "{}", start.display());
        }
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// In a process of its own, where nothing else opens handles.
    #[test]
    fn no_handle_is_left_over() {
        finish(child_command(&exe(), "handles|").spawn().unwrap());
    }

    fn handles() {
        let count = || {
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            n
        };
        let server = Running::new(&test_rights(), |conn| {
            if let Some(bytes) = conn.read() {
                if bytes == b"who" {
                    conn.caller();
                }
                conn.write(&bytes);
            }
        });
        let round = |n: u32| {
            for i in 0..n {
                match i % 5 {
                    0 => drop(Raw::new(&server.name)),
                    1 => drop(Raw::new(&server.name).put(&[9, 0])),
                    2 => drop(Raw::new(&server.name).put(&[9, 0, 0, 0, 1, 2])),
                    // Gone before the answer.
                    3 => drop(Raw::new(&server.name).put(&[1, 0, 0, 0, 1])),
                    _ => server.works(),
                }
            }
            for _ in 0..n / 100 {
                say(&server.name, b"who").unwrap();
            }
            server.works();
        };
        round(500);
        let before = count();
        round(10_000);
        let after = count();
        println!("handles: {before} before, {after} after");
        assert!(after <= before + 3, "{before} before, {after} after");
        server.end();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_the_real_pipe() {
        let (tx, rx) = mpsc::channel();
        let server = Running::new(&rights().unwrap(), move |conn| {
            if let Some(bytes) = conn.read() {
                let _ = tx.send(conn.caller());
                conn.write(&bytes);
            }
        });
        assert_eq!(
            run_child_unelevated(CHILD, &format!("real|{}", server.name)),
            0
        );
        if !from_network() {
            let caller = rx.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
            assert!(caller.path.eq_ignore_ascii_case(exe().to_str().unwrap()));
            assert_eq!(ask(&server.name, b"hello").unwrap(), b"hello");
        }
        assert!(server.end() < MS(400));
    }
}
