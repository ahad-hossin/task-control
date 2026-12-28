//! Asks GitHub, by WinHTTP. What comes back is not to be believed before `update::verify`.
//!
//! A process of its own does it, for as long as it takes, so that nothing from the internet is read
//! with administrator rights: see `fetch` and `child`.
//!
//! WinHTTP finds the proxy of the user and checks the certificate as Windows always does. It gets
//! no cookies and never signs in, neither to a server nor to a proxy: a false one would get the
//! hash of the password.

use std::ffi::{c_void, OsString};
use std::io::{PipeReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows::core::{w, Owned, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    SetHandleInformation, E_ACCESSDENIED, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE,
};

use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, ResumeThread, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_SUSPENDED,
};

use super::{allowed, Address, Rule, Version, BASE, KEYS, MAX_NEWS, MAX_PROGRAM};
use crate::launch::{limited, start_restricted};
use crate::single::{is_elevated, join_args, wide};

/// The argument for the process that asks the network.
pub(crate) const CHILD: &str = "--fetch";

/// How often GitHub may send us on.
const REDIRECTS: usize = 5;
/// How long the other side may be silent, in milliseconds.
const PATIENCE: i32 = if cfg!(test) { 3_000 } else { 30_000 };

/// Why there is no file. The numbers are exit codes of the child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Also when it broke off on the way or took too long.
    NoConnection = 10,
    /// Sent on to a place that is not GitHub: "Get this version by hand."
    NewPlace,
    /// Something else than the file.
    BadAnswer,
    TooLong,
    /// What came could not be passed on.
    NotWritten,
    /// There is no key yet, so nothing was asked. The child also says it when it is asked for
    /// something else than a file of ours, or has administrator rights.
    Off,
    /// The child could not be started, or ended in another way.
    Broken,
    /// 404: there is no such file. For the news it means that nothing was published yet.
    NotFound,
}

impl From<windows::core::Error> for Failure {
    fn from(_: windows::core::Error) -> Failure {
        Failure::NoConnection
    }
}

/// A handle of WinHTTP.
struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Handle, Failure> {
        if handle.is_null() {
            return Err(Failure::NoConnection);
        }
        Ok(Handle(handle))
    }

    fn set(&self, option: u32, value: u32) -> windows::core::Result<()> {
        // SAFETY: the handle is open, and each of our options is one number.
        unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_le_bytes())) }
    }

    /// A line of the answer's head.
    fn header(&self, what: u32) -> Option<String> {
        let mut text = vec![0u16; 8192];
        let mut len = size_of_val(&text[..]) as u32;
        let to = Some(text.as_mut_ptr().cast());
        // SAFETY: `len` is the size of `text` in bytes. Windows makes it that of the answer.
        unsafe { WinHttpQueryHeaders(self.0, what, PCWSTR::null(), to, &mut len, null_mut()) }
            .ok()?;
        String::from_utf16(&text[..len as usize / 2]).ok()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Writes the file at `url` to `out`, at most `max` bytes. `rule` also decides about every place we
/// are sent on to. After a failure, part of it may have been written.
pub fn get(url: &str, rule: Rule, max: u64, out: &mut dyn Write) -> Result<(), Failure> {
    let mut address = rule(url).ok_or(Failure::NewPlace)?;
    let (name, proxy) = (w!("TaskControl"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY);
    // SAFETY: plain calls; the handle is closed by `Handle`.
    let session = unsafe {
        let session = Handle::new(WinHttpOpen(name, proxy, None, None, 0))?;
        WinHttpSetTimeouts(session.0, PATIENCE, PATIENCE, PATIENCE, PATIENCE)?;
        session
    };
    let tls_1_2 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
    // Windows 10 does not know TLS 1.3 here.
    session
        .set(
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            tls_1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        )
        .or_else(|_| session.set(WINHTTP_OPTION_SECURE_PROTOCOLS, tls_1_2))?;
    for _ in 0..=REDIRECTS {
        let Some(location) = ask(&session, &address, max, out)? else {
            return Ok(());
        };
        address = follow(&address, &location, rule).ok_or(Failure::NewPlace)?;
    }
    Err(Failure::BadAnswer)
}

/// One request. Returns where it sends us on to, or `None` when the file is written.
fn ask(
    session: &Handle,
    address: &Address,
    max: u64,
    out: &mut dyn Write,
) -> Result<Option<String>, Failure> {
    let (host, path) = (HSTRING::from(&address.host), HSTRING::from(&address.path));
    let flags = if address.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: the texts outlive the calls; the handles are closed by `Handle`, the request first.
    let (_connection, request) = unsafe {
        let connection = Handle::new(WinHttpConnect(session.0, &host, address.port, 0))?;
        let request = WinHttpOpenRequest(connection.0, w!("GET"), &path, None, None, null(), flags);
        (connection, Handle::new(request)?)
    };
    request.set(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION,
    )?;
    request.set(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    // SAFETY: the request is open; nothing is sent but its head.
    unsafe {
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, null_mut())?;
    }
    match request.header(WINHTTP_QUERY_STATUS_CODE).as_deref() {
        Some("200") => {}
        Some("301" | "302" | "303" | "307" | "308") => {
            let location = request.header(WINHTTP_QUERY_LOCATION);
            return location.map(Some).ok_or(Failure::BadAnswer);
        }
        Some("404") => return Err(Failure::NotFound),
        _ => return Err(Failure::BadAnswer),
    }
    let length = request.header(WINHTTP_QUERY_CONTENT_LENGTH);
    let length = length.and_then(|length| length.parse::<u64>().ok());
    if length.is_some_and(|length| length > max) {
        return Err(Failure::TooLong);
    }
    let (mut buf, mut read) = (vec![0u8; 64 * 1024], 0);
    loop {
        let mut n = 0;
        let to = buf.as_mut_ptr().cast();
        // SAFETY: the length is that of `buf`.
        unsafe { WinHttpReadData(request.0, to, buf.len() as u32, &mut n)? };
        if n == 0 {
            break;
        }
        read += u64::from(n);
        if read > max {
            return Err(Failure::TooLong);
        }
        let done = out.write_all(&buf[..n as usize]);
        done.map_err(|_| Failure::NotWritten)?;
    }
    if length.is_some_and(|length| length != read) {
        return Err(Failure::NoConnection);
    }
    Ok(None)
}

/// Where a redirect leads. GitHub names the whole address; the same host without its name is also
/// understood, since a copy that is installed cannot learn it later.
fn follow(from: &Address, location: &str, rule: Rule) -> Option<Address> {
    if location.starts_with('/') && !location.starts_with("//") {
        let (kind, host, port) = (
            ["http", "https"][from.secure as usize],
            &from.host,
            from.port,
        );
        return rule(&format!("{kind}://{host}:{port}{location}"));
    }
    rule(location)
}

/// What there is to ask for. The child is told this and never an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// `update.txt` of the newest version.
    News,
    /// The program itself.
    Program(Version),
}

impl Wanted {
    pub(super) fn read(args: impl Iterator<Item = OsString>) -> Option<Wanted> {
        let args: Vec<_> = args.collect();
        let args: Option<Vec<_>> = args.iter().map(|arg| arg.to_str()).collect();
        match args?[..] {
            ["news"] => Some(Wanted::News),
            ["program", version] => version.parse().ok().map(Wanted::Program),
            _ => None,
        }
    }

    pub(super) fn args(self) -> Vec<String> {
        match self {
            Wanted::News => vec![CHILD.into(), "news".into()],
            Wanted::Program(version) => {
                vec![CHILD.into(), "program".into(), version.to_string()]
            }
        }
    }

    pub(super) fn url(self, base: &str) -> String {
        match self {
            Wanted::News => format!("{base}latest/download/update.txt"),
            Wanted::Program(version) => format!("{base}download/v{version}/taskcontrol.exe"),
        }
    }

    fn max(self) -> u64 {
        match self {
            Wanted::News => MAX_NEWS,
            Wanted::Program(_) => MAX_PROGRAM,
        }
    }

    /// How long it may take in all.
    fn time(self) -> Duration {
        match self {
            Wanted::News => Duration::from_secs(2 * 60),
            Wanted::Program(_) => Duration::from_secs(30 * 60),
        }
    }
}

/// Writes what is wanted to `out`, at most `max` bytes. Blocks until it is there, for minutes if the
/// network is slow. After a failure, part of it may have been written. An error of `out` ends it,
/// also one from `flush`, which is called many times a second while nothing comes.
///
/// `Ok` only says that the child has ended well. Any program of the user can be in its place, and
/// what came may be short or wrong: the caller checks the size and the hash, or the signature. The
/// caller also sees to it that this is the installed copy and that updates are switched on.
pub fn fetch(wanted: Wanted, max: u64, out: &mut dyn Write) -> Result<(), Failure> {
    if KEYS.is_empty() {
        return Err(Failure::Off);
    }
    let child = Child::start(&wanted.args()).map_err(|_| Failure::Broken)?;
    child.receive(max, wanted.time(), out)
}

/// The process that `fetch` starts: `args` is what follows `--fetch`. Returns its exit code, 0 when
/// the whole file is written.
pub(crate) fn child(args: impl Iterator<Item = OsString>) -> i32 {
    let done = match Wanted::read(args) {
        Some(wanted) if !KEYS.is_empty() && !is_elevated() => {
            let url = wanted.url(BASE);
            get(&url, allowed, wanted.max(), &mut std::io::stderr())
        }
        _ => Err(Failure::Off),
    };
    exit_code(done)
}

pub(super) fn exit_code(done: Result<(), Failure>) -> i32 {
    done.map_or_else(|failure| failure as i32, |()| 0)
}

/// What the child's exit code says. It may be any number.
fn told(code: u32) -> Result<(), Failure> {
    use Failure::*;
    let all = [
        NoConnection,
        NewPlace,
        BadAnswer,
        TooLong,
        NotWritten,
        Off,
        NotFound,
    ];
    match code {
        0 => Ok(()),
        _ => Err(all
            .into_iter()
            .find(|failure| *failure as u32 == code)
            .unwrap_or(Broken)),
    }
}

/// Room in the pipe: what comes between two looks at it.
const ROOM: u32 = 256 * 1024;
const LOOK: u32 = 10;

/// Our own program without administrator rights. Any program of the user can change what it does,
/// so what it sends is worth no more than what the internet sends. It ends with this value, and
/// also when our process ends in any way.
pub(super) struct Child {
    process: Owned<HANDLE>,
    output: PipeReader,
    /// Windows ends the child when this is closed.
    _job: Owned<HANDLE>,
}

impl Child {
    /// It inherits one handle, the pipe it writes to. That is its error output, since the test
    /// program, which is the child in the tests, writes lines of its own to the other.
    pub(super) fn start(args: &[String]) -> windows::core::Result<Child> {
        let exe = wide(std::env::current_exe()?);
        let name = std::iter::once("taskcontrol".to_string());
        let mut line = join_args(name.chain(args.iter().cloned()).map(Into::into));
        let (mut output, mut theirs) = (HANDLE::default(), HANDLE::default());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: every handle is new, ours, and closed by its owner; the texts and `limits`
        // outlive the calls.
        unsafe {
            CreatePipe(&mut output, &mut theirs, None, ROOM)?;
            let (output, theirs) = (PipeReader::from_raw_handle(output.0), Owned::new(theirs));
            SetHandleInformation(*theirs, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
            let job = Owned::new(CreateJobObjectW(None, None)?);
            SetInformationJobObject(
                *job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )?;
            let app = PCWSTR(exe.as_ptr());
            let flags = CREATE_SUSPENDED | CREATE_NO_WINDOW;
            let made = start_restricted(app, &mut line, flags, PCWSTR::null(), Some(*theirs))?;
            let (process, thread) = (Owned::new(made.hProcess), Owned::new(made.hThread));
            // Suspended, so that it runs no line before all this is sure.
            if AssignProcessToJobObject(*job, *process).is_err()
                || !limited(*process)
                || ResumeThread(*thread) == u32::MAX
            {
                let _ = TerminateProcess(*process, 1);
                return Err(E_ACCESSDENIED.into());
            }
            Ok(Child {
                process,
                output,
                _job: job,
            })
        }
    }

    /// Writes what the child sends to `out`, at most `max` bytes, until the child ends. It is ended
    /// after `time`, whatever it does. `out` can end it at any time: see `fetch`.
    pub(super) fn receive(
        mut self,
        max: u64,
        time: Duration,
        out: &mut dyn Write,
    ) -> Result<(), Failure> {
        let (begun, mut buf) = (Instant::now(), vec![0u8; 64 * 1024]);
        let (mut left, mut wait) = (max, 0);
        while begun.elapsed() < time {
            // In this order: what it wrote before its end is still in the pipe. The end of the pipe
            // would not do, as another process may have got hold of the other side.
            // SAFETY: the handles are open and `ready` outlives the call.
            let (ended, ready) = unsafe {
                let ended = WaitForSingleObject(*self.process, wait) == WAIT_OBJECT_0;
                let (pipe, mut ready) = (HANDLE(self.output.as_raw_handle()), 0);
                let _ = PeekNamedPipe(pipe, None, 0, None, Some(&mut ready), None);
                (ended, ready)
            };
            if ready > 0 {
                // Does not wait, since something is there.
                let n = self.output.read(&mut buf).map_err(|_| Failure::Broken)?;
                left = left.checked_sub(n as u64).ok_or(Failure::TooLong)?;
                out.write_all(&buf[..n]).map_err(|_| Failure::NotWritten)?;
                wait = 0;
            } else if ended {
                let mut code = u32::MAX;
                // SAFETY: the handle is open and `code` outlives the call.
                let asked = unsafe { GetExitCodeProcess(*self.process, &mut code) };
                return asked.map_err(|_| Failure::Broken).and(told(code));
            } else {
                out.flush().map_err(|_| Failure::NotWritten)?;
                wait = LOOK;
            }
        }
        Err(Failure::NoConnection)
    }
}
