//! Services and drivers. S5.
//!
//! Names, descriptions and paths come from whoever installed the service and are cleaned before they
//! are shown. How careful to be with one is decided by what Windows says about it and by who owns
//! its file, so a harmful service cannot protect itself with a well-known name.

use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::core::{w, Error, Owned, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA,
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_DEPENDENCY_FAIL,
    ERROR_SERVICE_DISABLED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_LOGON_FAILED,
    ERROR_SERVICE_NOT_ACTIVE, ERROR_SERVICE_REQUEST_TIMEOUT, ERROR_SUCCESS, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{EqualSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::System::Services::{
    ControlServiceExW, DeleteService, EnumDependentServicesW, EnumServicesStatusExW,
    OpenSCManagerW, OpenServiceW, QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatus,
    QueryServiceStatusEx, StartServiceW, ENUM_SERVICE_STATUSW, ENUM_SERVICE_STATUS_PROCESSW,
    ENUM_SERVICE_TYPE, QUERY_SERVICE_CONFIGW, SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_ENUMERATE_SERVICE, SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_STOP, SERVICE_ACTIVE,
    SERVICE_CONFIG, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_LAUNCH_PROTECTED,
    SERVICE_CONTROL_STATUS_REASON_INFO, SERVICE_CONTROL_STATUS_REASON_PARAMSW,
    SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_DISABLED, SERVICE_DRIVER,
    SERVICE_ENUMERATE_DEPENDENTS, SERVICE_LAUNCH_PROTECTED_INFO, SERVICE_PAUSED,
    SERVICE_PAUSE_PENDING, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_START,
    SERVICE_START_PENDING, SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE,
    SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_STOP_REASON_FLAG_PLANNED, SERVICE_STOP_REASON_MAJOR_NONE,
    SERVICE_STOP_REASON_MINOR_NONE, SERVICE_WIN32,
};

use crate::apps::{clean, under, windows_dir, MAX_NAME};
use crate::lang;
use crate::reg::{self, Root};

/// `Service::start` if Windows does not say.
pub const START_UNKNOWN: u32 = u32::MAX;

/// How long `start` and `stop` take at most, with everything that has to stop first.
const LIMIT: Duration = Duration::from_secs(30);
const LOOK_AGAIN: Duration = Duration::from_millis(250);
const MAX_ABOUT: usize = 1024;
/// Owner of the files that are part of Windows. Not even an administrator can simply give a file to
/// it.
const TRUSTED_INSTALLER: PCWSTR =
    w!("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");

type Answer = std::result::Result<(), String>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Run {
    Stopped,
    Starting,
    Running,
    Stopping,
    Paused,
}

/// How careful to be with stopping it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Care {
    Free,
    /// Ask first; the reason.
    Warn(&'static str),
    /// Refused; the reason.
    Never(&'static str),
}

impl Care {
    /// With the reason in the language of the user.
    fn said(self) -> Care {
        match self {
            Care::Free => Care::Free,
            Care::Warn(why) => Care::Warn(lang::get(why)),
            Care::Never(why) => Care::Never(lang::get(why)),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Service {
    /// The same at every call. As the other program wrote it: for `start`, `stop` and for
    /// comparing, never to show.
    pub id: String,
    pub name: String,
    pub about: String,
    /// Command line, or file of a driver. Empty: Windows does not say.
    pub path: String,
    pub pid: u32,
    pub run: Run,
    /// `SERVICE_*_START`, or `START_UNKNOWN`.
    pub start: u32,
    pub driver: bool,
    /// It runs and accepts being stopped.
    pub can_stop: bool,
    pub care: Care,
}

const CORE: Care = Care::Never(n!("Windows cannot run without it"));
const SIGN_IN: Care = Care::Never(n!("Nobody can sign in without it"));
const UPDATES: Care = Care::Never(n!("Windows cannot check or install updates without it"));
const FIREWALL: Care = Care::Never(n!("The firewall is off without it"));
const SAFETY: Care = Care::Never(n!("It protects this PC from harmful programs"));
const PROTECTED: Care = Care::Never(n!("Windows protects it from being stopped"));
const DRIVER: Care = Care::Never(n!("Stopping a driver can crash Windows"));
const NETWORK: Care = Care::Warn(n!("The network and the internet may stop working"));
const SHARES: Care = Care::Warn(n!(
    "Shared folders and printers in your network may stop working"
));
const SOUND: Care = Care::Warn(n!("There is no sound without it"));
const LOOK: Care = Care::Warn(n!("Windows may look different or get slower"));
const UPDATING: Care = Care::Warn(n!("Windows does not download updates while it is stopped"));
const DEVICE: Care = Care::Warn(n!("It belongs to a device, which may stop working"));
const PART: Care = Care::Warn(n!(
    "It is part of Windows, and something in Windows may stop working"
));
const IN_WINDOWS: Care = Care::Warn(n!(
    "Its file is in the Windows folder, so Windows may need it"
));
const UNKNOWN: Care = Care::Warn(n!("Windows does not say which file it runs"));
const IMPOSTOR: Care = Care::Warn(n!("It has the name of a part of Windows but is not one"));

/// Services of Windows, by name and without case.
const KNOWN: [(&str, Care); 44] = [
    ("RpcSs", CORE),
    ("RpcEptMapper", CORE),
    ("DcomLaunch", CORE),
    ("BrokerInfrastructure", CORE),
    ("SystemEventsBroker", CORE),
    ("CoreMessagingRegistrar", CORE),
    ("Power", CORE), // lang: no
    ("PlugPlay", CORE),
    ("Schedule", CORE), // lang: no
    ("EventLog", CORE),
    ("StateRepository", CORE),
    ("LSM", SIGN_IN),
    ("ProfSvc", SIGN_IN),
    ("UserManager", SIGN_IN),
    ("SamSs", SIGN_IN),
    ("gpsvc", SIGN_IN),
    ("CryptSvc", UPDATES),
    ("TrustedInstaller", UPDATES),
    ("BFE", FIREWALL),
    ("mpssvc", FIREWALL),
    ("WinDefend", SAFETY),
    ("WdNisSvc", SAFETY),
    ("Sense", SAFETY), // lang: no
    ("SecurityHealthService", SAFETY),
    ("wscsvc", SAFETY),
    ("Dhcp", NETWORK),     // lang: no
    ("Dnscache", NETWORK), // lang: no
    ("NlaSvc", NETWORK),
    ("nsi", NETWORK),
    ("WlanSvc", NETWORK),
    ("LanmanWorkstation", SHARES),
    ("LanmanServer", SHARES),
    (
        "Winmgmt", // lang: no
        Care::Warn(n!("Many programs get facts about this PC from it")),
    ),
    (
        "Appinfo", // lang: no
        Care::Warn(n!(
            "Programs cannot ask for administrator rights without it"
        )),
    ),
    ("AudioSrv", SOUND),
    ("AudioEndpointBuilder", SOUND),
    ("Themes", LOOK), // lang: no
    ("FontCache", LOOK),
    (
        "WpnService",
        Care::Warn(n!("No notifications arrive without it")),
    ),
    (
        "TermService",
        Care::Warn(n!(
            "Remote Desktop ends, also if you are using it right now"
        )),
    ),
    (
        "Spooler", // lang: no
        Care::Warn(n!("Nothing can be printed without it")),
    ),
    ("wuauserv", UPDATING),
    ("BITS", UPDATING),
    (
        "VSS",
        Care::Warn(n!("Backups and restore points fail without it")),
    ),
];

/// Where the program of a service comes from.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Home {
    /// The file belongs to Windows.
    Windows,
    /// It came with a driver.
    Device,
    /// In the Windows folder, but not from Windows.
    Folder,
    Elsewhere,
    Unknown,
}

/// Services and drivers. An error if they cannot all be listed; one that refuses to say more is
/// there with what is known. Starts nothing.
pub fn list() -> Result<Vec<Service>> {
    let scm = manager()?;
    let mut all = Vec::new();
    // One after the other: each fits into one answer of Windows, so nothing can change in between.
    for kind in [SERVICE_WIN32, SERVICE_DRIVER] {
        // The most that Windows accepts, 256 KB. u64, because it holds structures.
        let mut buf = vec![0u64; 32 * 1024];
        let mut next = 0;
        loop {
            let (mut n, mut more) = (0, 0);
            // SAFETY: a buffer of `u64` seen as bytes. Windows fills it with `n` structures, whose
            // texts lie in the same buffer.
            let (done, found) = unsafe {
                let bytes =
                    std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), size_of_val(&buf[..]));
                let done = EnumServicesStatusExW(
                    *scm,
                    SC_ENUM_PROCESS_INFO,
                    kind,
                    SERVICE_STATE_ALL,
                    Some(bytes),
                    &mut more,
                    &mut n,
                    Some(&mut next),
                    None,
                );
                let first: *const ENUM_SERVICE_STATUS_PROCESSW = buf.as_ptr().cast();
                (done, std::slice::from_raw_parts(first, n as usize))
            };
            for s in found {
                all.extend(describe(*scm, s)?);
            }
            match done {
                Ok(()) => break,
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() && n > 0 => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(all)
}

/// ID and name of the running services that need this one, in the order to stop them.
pub fn dependents(id: &str) -> Result<Vec<(String, String)>> {
    let scm = manager()?;
    let service = open(*scm, id, SERVICE_ENUMERATE_DEPENDENTS)?;
    let mut buf = vec![0u64; 8 * 1024]; // the most that Windows accepts, 64 KB
    let (mut n, mut more) = (0, 0);
    let first: *mut ENUM_SERVICE_STATUSW = buf.as_mut_ptr().cast();
    // SAFETY: as in `list`. With those that need it indirectly, the last one started comes first.
    unsafe {
        let size = size_of_val(&buf[..]) as u32;
        EnumDependentServicesW(
            *service,
            SERVICE_ACTIVE,
            Some(first),
            size,
            &mut more,
            &mut n,
        )?;
        let found = std::slice::from_raw_parts(first, n as usize);
        Ok(found
            .iter()
            .map(|s| {
                (
                    text(s.lpServiceName),
                    shown(s.lpDisplayName, s.lpServiceName),
                )
            })
            .collect())
    }
}

/// Starts it and waits until it runs, for 30 seconds at most. `Err` is a text for the user.
pub fn start(id: &str) -> Answer {
    act(id, |id, _, end| {
        let all = list().map_err(|e| why(&e))?;
        let service = pick(&all, id)?;
        let name = &service.name;
        if service.driver {
            return Err(tf!(
                "{name} is a driver. Windows starts drivers itself",
                name = name
            ));
        }
        if service.run == Run::Running {
            return Ok(());
        }
        if service.run == Run::Stopping {
            return Err(tf!(
                "{name} is still stopping. Try again later",
                name = name
            ));
        }
        if service.start == SERVICE_DISABLED.0 {
            return Err(tf!(
                "{name} is disabled, so Windows does not start it. \
                 You can change that in the Services window of Windows",
                name = name
            ));
        }
        let failed = |e: Error| tf!("{name} did not start: {why}", name = name, why = why(&e));
        let scm = manager().map_err(failed)?;
        let h = open(*scm, id, SERVICE_START | SERVICE_QUERY_STATUS).map_err(failed)?;
        // SAFETY: `h` is a service handle.
        match unsafe { StartServiceW(*h, None) } {
            Err(e) if e.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => {
                return Err(failed(e))
            }
            _ => {}
        }
        let now = wait(*h, end, |s| {
            s.dwCurrentState != SERVICE_START_PENDING && s.dwCurrentState != SERVICE_STOP_PENDING
        });
        let now = now.map_err(failed)?;
        let error = now.dwWin32ExitCode;
        Err(match run_of(now.dwCurrentState) {
            Run::Running | Run::Paused => return Ok(()),
            Run::Stopped if error == 0 => tf!(
                "{name} started and ended by itself. \
                 Some services do that when there is nothing to do",
                name = name
            ),
            Run::Stopped => tf!(
                "{name} started and ended with error {error}",
                name = name,
                error = error
            ),
            Run::Starting | Run::Stopping => {
                tf!("{name} is still starting. Look again later", name = name)
            }
        })
    })
}

/// Stops it and waits until it has ended, for 30 seconds at most. `Err` is a text for the user; if
/// it says "still stopping", the list shows how it goes on. Services that need this one are stopped
/// first `with_dependents`, and are named in the text without.
pub fn stop(id: &str, with_dependents: bool) -> Answer {
    act(id, move |id, claim, end| {
        let all = list().map_err(|e| why(&e))?;
        let service = pick(&all, id)?;
        if service.run == Run::Stopped {
            return Ok(());
        }
        may_stop(service, &[], true)?;
        let first = dependents(id).map_err(|e| why(&e))?;
        let first: Vec<_> = first
            .iter()
            .map(|(id, _)| pick(&all, id))
            .collect::<std::result::Result<_, _>>()?;
        may_stop(service, &first, with_dependents)?;
        for s in &first {
            claim.add(&s.id, &s.name)?;
        }
        let scm = manager().map_err(|e| why(&e))?;
        let mut stopped = Vec::new();
        for s in first.into_iter().chain([service]) {
            if let Err(text) = stop_one(*scm, s, end) {
                return Err(if stopped.is_empty() {
                    text
                } else {
                    {
                        let names = stopped.join(", ");
                        format!("{text}. {}", tf!("Already stopped: {names}", names = names))
                    }
                });
            }
            stopped.push(s.name.clone());
        }
        Ok(())
    })
}

/// The decision before anything is touched. `first`: the running services that need `service`.
/// Removes a service that stands still. The caller has checked that it may go.
pub(crate) fn delete(id: &str) -> Answer {
    let run = || -> Result<bool> {
        // `DELETE`, the right.
        let h = open(*manager()?, id, 0x1_0000 | SERVICE_QUERY_STATUS)?;
        let mut now = SERVICE_STATUS::default();
        // SAFETY: the handle is open.
        unsafe {
            QueryServiceStatus(*h, &mut now)?;
            if now.dwCurrentState != SERVICE_STOPPED {
                return Ok(false);
            }
            DeleteService(*h)?;
        }
        Ok(true)
    };
    match run() {
        Ok(true) => Ok(()),
        Ok(false) => Err(t!("It is still running").into()),
        Err(e) => Err(why(&e)),
    }
}

fn may_stop(service: &Service, first: &[&Service], with_dependents: bool) -> Answer {
    let refused = |s: &Service| match s.care {
        Care::Never(why) => Some(why), // from `list`, so it is `said` already
        _ if !s.can_stop && s.run != Run::Stopping => {
            Some(t!("It does not accept being stopped now"))
        }
        _ => None,
    };
    let name = &service.name;
    if let Some(why) = refused(service) {
        return Err(tf!(
            "{name} cannot be stopped. {why}",
            name = name,
            why = why
        ));
    }
    for s in first {
        if let Some(why) = refused(s) {
            return Err(tf!(
                "{name} cannot be stopped, because {other} needs it and cannot be stopped. {why}",
                name = name,
                other = s.name,
                why = why
            ));
        }
    }
    if !first.is_empty() && !with_dependents {
        let names: Vec<_> = first.iter().map(|s| &*s.name).collect();
        return Err(tf!(
            "These services need {name} and have to stop first: {names}",
            name = name,
            names = names.join(", ")
        ));
    }
    Ok(())
}

fn stop_one(scm: SC_HANDLE, service: &Service, end: Instant) -> Answer {
    let name = &service.name;
    let failed = |e: Error| tf!("{name} did not stop: {why}", name = name, why = why(&e));
    if Instant::now() >= end {
        return Err(tf!("There was no time left to stop {name}", name = name));
    }
    let h = open(scm, &service.id, SERVICE_STOP | SERVICE_QUERY_STATUS).map_err(failed)?;
    let mut how = SERVICE_CONTROL_STATUS_REASON_PARAMSW {
        dwReason: SERVICE_STOP_REASON_FLAG_PLANNED
            | SERVICE_STOP_REASON_MAJOR_NONE
            | SERVICE_STOP_REASON_MINOR_NONE,
        ..Default::default()
    };
    let level = SERVICE_CONTROL_STATUS_REASON_INFO;
    // SAFETY: `how` is the structure that goes with `level`.
    let sent =
        unsafe { ControlServiceExW(*h, SERVICE_CONTROL_STOP, level, &raw mut how as *mut _) };
    if let Err(e) = sent {
        let code = e.code();
        if code == ERROR_SERVICE_NOT_ACTIVE.to_hresult() {
            return Ok(());
        }
        // The first: it has the order and has not answered. The second: it is on its way already.
        let later = [
            ERROR_SERVICE_REQUEST_TIMEOUT,
            ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
        ];
        if !later.iter().any(|l| l.to_hresult() == code) {
            return Err(failed(e));
        }
    }
    let now = wait(*h, end, |s| s.dwCurrentState == SERVICE_STOPPED).map_err(failed)?;
    if now.dwCurrentState == SERVICE_STOPPED {
        Ok(())
    } else {
        Err(tf!(
            "{name} is still stopping. Look again later",
            name = name
        ))
    }
}

/// Looks until `done` or the end of the time, and returns what it saw last.
fn wait(
    h: SC_HANDLE,
    end: Instant,
    done: impl Fn(&SERVICE_STATUS_PROCESS) -> bool,
) -> Result<SERVICE_STATUS_PROCESS> {
    loop {
        let mut now = SERVICE_STATUS_PROCESS::default();
        // SAFETY: the bytes of `now`, which holds only numbers.
        unsafe {
            let bytes = std::slice::from_raw_parts_mut((&raw mut now).cast(), size_of_val(&now));
            QueryServiceStatusEx(h, SC_STATUS_PROCESS_INFO, Some(bytes), &mut 0)?;
        }
        let left = end.saturating_duration_since(Instant::now());
        if done(&now) || left.is_zero() {
            return Ok(now);
        }
        std::thread::sleep(left.min(LOOK_AGAIN));
    }
}

/// IDs of the services that are being started or stopped.
static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps others from starting or stopping the same services.
struct Claim(Vec<String>);

impl Claim {
    fn add(&mut self, id: &str, name: &str) -> Answer {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        if busy.iter().any(|b| b.eq_ignore_ascii_case(id)) {
            let name = clean(name, MAX_NAME);
            return Err(tf!("{name} is still being started or stopped", name = name));
        }
        busy.push(id.into());
        self.0.push(id.into());
        Ok(())
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        busy.retain(|b| !self.0.contains(b));
    }
}

/// Runs `job` on a thread of its own, because Windows can hold on to it for longer than `LIMIT`. The
/// service stays claimed until that thread has ended.
fn act(id: &str, job: impl FnOnce(&str, &mut Claim, Instant) -> Answer + Send + 'static) -> Answer {
    let mut claim = Claim(Vec::new());
    claim.add(id, id)?;
    let end = Instant::now() + LIMIT;
    let (send, answer) = channel();
    let own = id.to_owned();
    let run = move || {
        let result = job(&own, &mut claim, end);
        drop(claim);
        let _ = send.send(result);
    };
    let thread = std::thread::Builder::new().name("service".into());
    thread
        .spawn(run)
        .map_err(|_| t!("Windows has no memory left for this").to_string())?;
    // A little more than the job takes for itself, so that its own answer comes through.
    let answer = answer.recv_timeout(LIMIT + Duration::from_secs(1));
    answer.unwrap_or_else(|_| {
        let name = clean(id, MAX_NAME);
        Err(tf!(
            "{name} has not answered yet. Look again later",
            name = name
        ))
    })
}

fn pick<'a>(all: &'a [Service], id: &str) -> std::result::Result<&'a Service, String> {
    let found = all.iter().find(|s| s.id.eq_ignore_ascii_case(id));
    found.ok_or_else(|| tf!("{name} is gone", name = clean(id, MAX_NAME)))
}

/// In plain words, or what Windows calls it.
fn why(e: &Error) -> String {
    let known = [
        (ERROR_ACCESS_DENIED, n!("Windows does not allow it")),
        (ERROR_SERVICE_DOES_NOT_EXIST, n!("It is gone")),
        (
            ERROR_SERVICE_DISABLED,
            n!("It, or a service it needs, is disabled"),
        ),
        (
            ERROR_SERVICE_DEPENDENCY_FAIL,
            n!("A service it needs did not start"),
        ),
        (
            ERROR_SERVICE_LOGON_FAILED,
            n!("The account it runs as cannot sign in"),
        ),
        (
            ERROR_SERVICE_REQUEST_TIMEOUT,
            n!("It did not answer in time"),
        ),
        (ERROR_FILE_NOT_FOUND, n!("Its file is missing")),
    ];
    let known = known.iter().find(|(k, _)| k.to_hresult() == e.code());
    known.map_or_else(|| e.message(), |(_, text)| lang::get(text).into())
}

fn manager() -> Result<Owned<SC_HANDLE>> {
    let access = SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE;
    // SAFETY: the handle is closed once.
    unsafe { Ok(Owned::new(OpenSCManagerW(None, None, access)?)) }
}

fn open(scm: SC_HANDLE, id: &str, access: u32) -> Result<Owned<SC_HANDLE>> {
    // SAFETY: the handle is closed once.
    unsafe { Ok(Owned::new(OpenServiceW(scm, &HSTRING::from(id), access)?)) }
}

/// `None`: it was removed a moment ago.
fn describe(scm: SC_HANDLE, s: &ENUM_SERVICE_STATUS_PROCESSW) -> Result<Option<Service>> {
    let id = text(s.lpServiceName);
    let status = &s.ServiceStatusProcess;
    let driver = status.dwServiceType.0 & SERVICE_DRIVER.0 != 0;
    let run = run_of(status.dwCurrentState);
    let (mut path, mut start, mut about) = (String::new(), START_UNKNOWN, String::new());
    let mut protected = false;
    match open(scm, &id, SERVICE_QUERY_CONFIG) {
        Ok(h) => {
            let mut buf = [0u64; 1024]; // the most that Windows writes, 8 KB
            let size = size_of_val(&buf) as u32;
            let config: *mut QUERY_SERVICE_CONFIGW = buf.as_mut_ptr().cast();
            // SAFETY: the buffer is aligned for the structure, whose texts lie in it too.
            unsafe {
                if QueryServiceConfigW(*h, Some(config), size, &mut 0).is_ok() {
                    path = text((*config).lpBinaryPathName);
                    start = (*config).dwStartType.0;
                }
                let info = SERVICE_CONFIG_DESCRIPTION;
                if let Some(d) = config2::<SERVICE_DESCRIPTIONW>(*h, info, &mut buf) {
                    about = clean(&text(d.lpDescription), MAX_ABOUT);
                }
                let info = SERVICE_CONFIG_LAUNCH_PROTECTED;
                protected = !driver // which is refused in any case
                    && config2::<SERVICE_LAUNCH_PROTECTED_INFO>(*h, info, &mut buf)
                        .is_some_and(|p| p.dwLaunchProtected != 0);
            }
        }
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => return Ok(None),
        Err(_) => {}
    }
    let base = base_name(&id, status.dwServiceType);
    let care = if driver {
        DRIVER
    } else if protected {
        match care(base, Home::Windows) {
            known @ Care::Never(_) => known,
            _ => PROTECTED,
        }
    } else {
        care(base, home(&id, base, &path))
    };
    let care = care.said();
    Ok(Some(Service {
        name: shown(s.lpDisplayName, s.lpServiceName),
        id,
        about,
        path: clean(&path, MAX_ABOUT),
        pid: status.dwProcessId,
        run,
        start,
        driver,
        can_stop: matches!(run, Run::Running | Run::Paused)
            && status.dwControlsAccepted & SERVICE_ACCEPT_STOP != 0,
        care,
    }))
}

/// `T` must be the structure that Windows writes for `info`.
unsafe fn config2<T: Copy>(h: SC_HANDLE, info: SERVICE_CONFIG, buf: &mut [u64]) -> Option<T> {
    let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), size_of_val(buf));
    QueryServiceConfig2W(h, info, Some(bytes), &mut 0).ok()?;
    Some(*buf.as_ptr().cast::<T>())
}

/// `p` must be null or a text that Windows has written.
fn text(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: see above.
    String::from_utf16_lossy(unsafe { p.as_wide() })
}

fn shown(name: PWSTR, id: PWSTR) -> String {
    let names = [name, id].map(|n| clean(&text(n), MAX_NAME));
    let name = names.into_iter().find(|n| !n.is_empty());
    name.unwrap_or_else(|| t!("Unnamed").into())
}

fn run_of(state: SERVICE_STATUS_CURRENT_STATE) -> Run {
    match state {
        SERVICE_STOPPED => Run::Stopped,
        SERVICE_START_PENDING => Run::Starting,
        SERVICE_STOP_PENDING => Run::Stopping,
        SERVICE_PAUSED | SERVICE_PAUSE_PENDING => Run::Paused,
        _ => Run::Running, // and SERVICE_CONTINUE_PENDING
    }
}

/// Each user who signs in gets copies of some services. Windows marks them, and names them like the
/// original with `_` and a number behind it.
fn base_name(id: &str, kind: ENUM_SERVICE_TYPE) -> &str {
    const USER_COPY: u32 = 0x80; // SERVICE_USERSERVICE_INSTANCE
    match id.rsplit_once('_') {
        Some((base, _)) if kind.0 & USER_COPY != 0 => base,
        _ => id,
    }
}

fn care(base: &str, home: Home) -> Care {
    let known = KNOWN.iter().find(|(n, _)| n.eq_ignore_ascii_case(base));
    match (known, home) {
        (Some(_), Home::Elsewhere | Home::Folder | Home::Device) => IMPOSTOR,
        (Some((_, care)), Home::Windows | Home::Unknown) => *care,
        (None, Home::Windows) => PART,
        (None, Home::Device) => DEVICE,
        (None, Home::Folder) => IN_WINDOWS,
        (None, Home::Unknown) => UNKNOWN,
        (None, Home::Elsewhere) => Care::Free,
    }
}

fn home(id: &str, base: &str, path: &str) -> Home {
    let mut file = file_of(path);
    let windows = windows_dir();
    if file.eq_ignore_ascii_case(&format!(r"{windows}\System32\svchost.exe")) {
        // Runs what is in a DLL, and that may be from anyone.
        match service_dll(id, base) {
            Some(dll) => file = file_of(&dll),
            None => return Home::Unknown,
        }
    }
    if file.is_empty() || windows.is_empty() {
        return Home::Unknown;
    }
    if under(&file, &format!(r"{windows}\System32\DriverStore")) {
        return Home::Device;
    }
    // Only on the drive of Windows: another one could be asleep, and has no part of Windows.
    let drive = |path: &str| path.get(..3).map(str::to_ascii_lowercase);
    let same_drive = drive(&file) == drive(windows);
    match (
        same_drive.then(|| owned_by_windows(&file)),
        under(&file, windows),
    ) {
        (Some(Some(true)), _) => Home::Windows,
        (Some(None), _) => Home::Unknown,
        (_, true) => Home::Folder,
        _ => Home::Elsewhere,
    }
}

/// `base` is the ID without what Windows adds for a user.
pub(crate) fn service_dll(id: &str, base: &str) -> Option<String> {
    const ALL: &str = r"SYSTEM\CurrentControlSet\Services";
    [id, base].iter().find_map(|name| {
        let keys = [
            format!(r"{ALL}\{name}\Parameters"),
            format!(r"{ALL}\{name}"),
        ];
        let dll = |key: &String| reg::text(Root::Machine, key, "ServiceDll").ok()?;
        keys.iter().find_map(dll).filter(|d| !d.is_empty())
    })
}

/// The file of a command line as services have it, as a full path. The Windows folder is asked from
/// Windows and not from `%SystemRoot%`, which any program of the user can change for us.
fn file_of(path: &str) -> String {
    let path = path.trim();
    let file = match path.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next().unwrap_or_default(),
        None => {
            // No upper or lower case letters of another length: the places fit both texts.
            let lower = path.to_ascii_lowercase();
            let end = [".exe ", ".dll "]
                .iter()
                .filter_map(|e| lower.find(e))
                .min();
            &path[..end.map_or(path.len(), |e| e + 4)]
        }
    };
    full(file)
}

/// The start of a path or command line as only services write it, as other programs do.
pub(crate) fn full(file: &str) -> String {
    let file = file.strip_prefix(r"\??\").unwrap_or(file);
    let windows = windows_dir();
    for start in [r"%systemroot%\", r"%windir%\", r"\systemroot\"] {
        if let Some((head, rest)) = file.split_at_checked(start.len()) {
            if head.eq_ignore_ascii_case(start) {
                return format!(r"{windows}\{rest}");
            }
        }
    }
    let system = file.get(..9);
    if system.is_some_and(|s| s.eq_ignore_ascii_case(r"system32\")) {
        return format!(r"{windows}\{file}");
    }
    file.into()
}

/// `None` if Windows does not say.
fn owned_by_windows(file: &str) -> Option<bool> {
    let (mut owner, mut windows) = (PSID::default(), PSID::default());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `owner` points into `sd`; `sd` and `windows` are freed once, null is allowed.
    unsafe {
        let file = HSTRING::from(file);
        let info = OWNER_SECURITY_INFORMATION;
        let to = Some(&raw mut owner);
        let e = GetNamedSecurityInfoW(&file, SE_FILE_OBJECT, info, to, None, None, None, &mut sd);
        let made = ConvertStringSidToSidW(TRUSTED_INSTALLER, &mut windows);
        let ok = e == ERROR_SUCCESS && made.is_ok() && !owner.is_invalid();
        let same = ok.then(|| EqualSid(owner, windows).is_ok());
        LocalFree(Some(HLOCAL(sd.0)));
        LocalFree(Some(HLOCAL(windows.0)));
        same
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::System::Services::{
        ChangeServiceConfigW, CreateServiceW, RegisterServiceCtrlHandlerExW, SetServiceStatus,
        StartServiceCtrlDispatcherW, SC_MANAGER_ALL_ACCESS, SERVICE_ALL_ACCESS,
        SERVICE_DEMAND_START, SERVICE_ERROR, SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE,
        SERVICE_RUNNING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };

    use super::*;
    use crate::single::is_elevated;

    fn made_up(name: &str, care: Care, can_stop: bool) -> Service {
        Service {
            id: name.into(),
            name: name.into(),
            about: String::new(),
            path: String::new(),
            pid: 4,
            run: Run::Running,
            start: 3,
            driver: false,
            can_stop,
            care,
        }
    }

    #[test]
    fn names_without_case_and_only_for_files_of_windows() {
        let never = "RpcSs RpcEptMapper DcomLaunch LSM BrokerInfrastructure SystemEventsBroker \
            CoreMessagingRegistrar Power PlugPlay ProfSvc UserManager SamSs gpsvc Schedule \
            EventLog StateRepository CryptSvc TrustedInstaller BFE mpssvc WinDefend WdNisSvc \
            Sense SecurityHealthService wscsvc";
        let warn = "Dhcp Dnscache NlaSvc nsi WlanSvc LanmanWorkstation LanmanServer Winmgmt \
            Appinfo AudioSrv AudioEndpointBuilder Themes FontCache WpnService TermService \
            Spooler wuauserv BITS VSS";
        let mut n = 0;
        for (names, is_never) in [(never, true), (warn, false)] {
            for name in names.split_whitespace() {
                n += 1;
                for name in [name.into(), name.to_uppercase(), name.to_lowercase()] {
                    for home in [Home::Windows, Home::Unknown] {
                        let care = care(&name, home);
                        assert_eq!(matches!(care, Care::Never(_)), is_never, "{name}");
                        assert!(![Care::Free, PART, UNKNOWN].contains(&care), "{name}");
                    }
                    assert_eq!(care(&name, Home::Elsewhere), IMPOSTOR);
                }
            }
        }
        assert_eq!(n, KNOWN.len());
        assert_eq!(care("Other", Home::Elsewhere), Care::Free);
        for home in [Home::Windows, Home::Device, Home::Folder, Home::Unknown] {
            assert!(matches!(care("Other", home), Care::Warn(_)));
        }
    }

    #[test]
    fn copies_for_a_user() {
        let copy = ENUM_SERVICE_TYPE(0xe0);
        assert_eq!(base_name("CDPUserSvc_1a2b", copy), "CDPUserSvc");
        assert_eq!(base_name("My_Svc_1a2b", copy), "My_Svc");
        assert_eq!(base_name("RpcSs_1a2b", SERVICE_WIN32), "RpcSs_1a2b");
    }

    #[test]
    fn files_of_services() {
        let w = windows_dir();
        let sys = format!(r"{w}\System32\drivers\a.sys");
        for (path, file) in [
            (
                r"%SystemRoot%\System32\svchost.exe -k x -p",
                format!(r"{w}\System32\svchost.exe"),
            ),
            (r"\SystemRoot\System32\drivers\a.sys", sys.clone()),
            (r"System32\drivers\a.sys", sys),
            (r"\??\C:\x y\a.sys", r"C:\x y\a.sys".into()),
            (r#""C:\x y\a.exe" -s "b.exe""#, r"C:\x y\a.exe".into()),
            (r"C:\x y\a.EXE -b c.exe", r"C:\x y\a.EXE".into()),
            ("", String::new()),
            ("ü", "ü".into()),
        ] {
            assert_eq!(file_of(path), file);
        }
        // Our own test program is not part of Windows, whatever the name says.
        let own = std::env::current_exe().unwrap().display().to_string();
        assert_eq!(
            home("RpcSs", "RpcSs", &format!("\"{own}\"")),
            Home::Elsewhere
        );
        let cmd = r"%SystemRoot%\System32\cmd.exe /c x";
        assert_eq!(home("x", "x", cmd), Home::Windows);
        assert_eq!(
            home("x", "x", r"%SystemRoot%\System32\gone.exe"),
            Home::Unknown
        );
        let host = r"%SystemRoot%\System32\svchost.exe -k x";
        let none = "TaskControl.None";
        assert_eq!(home(none, none, host), Home::Unknown);
        assert_eq!(home("Schedule", "Schedule", host), Home::Windows);
    }

    #[test]
    fn what_may_stop() {
        let free = made_up("A", Care::Free, true);
        let warn = made_up("B", PART, true);
        let never = made_up("C", CORE, true);
        let deaf = made_up("D", Care::Free, false);
        assert_eq!(may_stop(&free, &[], false), Ok(()));
        assert_eq!(may_stop(&free, &[&warn], true), Ok(()));
        let text = may_stop(&free, &[&warn, &free], false).unwrap_err();
        assert_eq!(text, "These services need A and have to stop first: B, A");
        for (s, first) in [
            (&never, &[][..]),
            (&deaf, &[]),
            (&free, &[&warn, &never]),
            (&free, &[&deaf]),
        ] {
            let text = may_stop(s, first, true).unwrap_err();
            assert!(text.contains("cannot be stopped"));
        }
        let ending = Service {
            run: Run::Stopping,
            ..deaf
        };
        assert_eq!(may_stop(&ending, &[], false), Ok(()));
    }

    #[test]
    fn one_action_at_a_time() {
        let id = "TaskControl.Claim";
        let mut a = Claim(Vec::new());
        a.add(id, "x").unwrap();
        let mut b = Claim(Vec::new());
        b.add("TaskControl.Other", "x").unwrap();
        let text = b.add("taskcontrol.claim", "My service").unwrap_err();
        assert_eq!(text, "My service is still being started or stopped");
        assert!(start(id).unwrap_err().contains("still being"));
        drop(b);
        assert!(start(id).unwrap_err().contains("still being"));
        drop(a);
        assert_eq!(start(id).unwrap_err(), "TaskControl.Claim is gone");
        assert_eq!(stop(id, true).unwrap_err(), "TaskControl.Claim is gone");
    }

    /// In a process of its own, because other tests here count handles.
    #[test]
    fn list_of_this_pc() {
        crate::recorder::in_child("system::services::tests::child_list");
    }

    /// Reads, and asks for one thing that is refused before Windows hears of it.
    #[test]
    #[ignore = "run in a child process by list_of_this_pc"]
    fn child_list() {
        let begun = Instant::now();
        let all = list().unwrap();
        println!("{} in {:?}", all.len(), begun.elapsed());
        let count = |f: fn(&Service) -> bool| all.iter().filter(|s| f(s)).count();
        println!(
            "drivers {}, never {}, warn {}, free {}, start unknown {}",
            count(|s| s.driver),
            count(|s| !s.driver && matches!(s.care, Care::Never(_))),
            count(|s| matches!(s.care, Care::Warn(_))),
            count(|s| s.care == Care::Free),
            count(|s| s.start == START_UNKNOWN),
        );
        let mut ids: Vec<_> = all.iter().map(|s| s.id.to_lowercase()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert!(all.len() == ids.len() && ids.len() > 100);
        let rpc = pick(&all, "rpcss").unwrap();
        assert_eq!((rpc.run, rpc.care, rpc.driver), (Run::Running, CORE, false));
        assert!(rpc.pid != 0 && !rpc.name.is_empty() && !rpc.about.is_empty());
        assert!(count(|s| s.driver && s.run == Run::Running && s.care == DRIVER) > 0);
        assert!(dependents("nsi").is_ok() && dependents("TaskControl.None").is_err());
        let text = stop("RpcSs", true).unwrap_err();
        assert!(text.contains("Windows cannot run without it"), "{text}");
    }

    // ---- With administrator rights ----

    static ENDED: AtomicBool = AtomicBool::new(false);
    const DEAF: *const c_void = 1 as _;

    unsafe extern "system" fn on_control(
        kind: u32,
        _: u32,
        _: *mut c_void,
        context: *mut c_void,
    ) -> u32 {
        if kind == SERVICE_CONTROL_STOP {
            if context.cast_const() == DEAF {
                std::thread::sleep(Duration::from_secs(300));
            }
            ENDED.store(true, Ordering::Release);
        }
        0
    }

    unsafe extern "system" fn service_main(_: u32, args: *mut PWSTR) {
        let deaf = text(*args).ends_with("Deaf").then_some(DEAF);
        let h = RegisterServiceCtrlHandlerExW(*args, Some(on_control), deaf).unwrap();
        let mut now = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: SERVICE_RUNNING,
            dwControlsAccepted: SERVICE_ACCEPT_STOP,
            ..Default::default()
        };
        SetServiceStatus(h, &now).unwrap();
        // Ends in any case, should the test have failed.
        let begun = Instant::now();
        while !ENDED.load(Ordering::Acquire) && begun.elapsed().as_secs() < 300 {
            std::thread::sleep(Duration::from_millis(20));
        }
        now.dwCurrentState = SERVICE_STOPPED;
        now.dwControlsAccepted = 0;
        SetServiceStatus(h, &now).unwrap();
    }

    /// The test services run this very program with this test. Started by hand, it does nothing.
    #[test]
    #[ignore = "the test services of admin_service_start_stop run this"]
    fn service_child() {
        let mut name = [0u16];
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        println!("{:?}", unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr())
        });
    }

    /// Ends and deletes the test services, also after a failure.
    struct Made(Vec<String>);

    impl Drop for Made {
        fn drop(&mut self) {
            let all = list().unwrap_or_default();
            let scm = manager().unwrap();
            for id in &self.0 {
                if let Some(s) = pick(&all, id).ok().filter(|s| s.pid != 0) {
                    let pid = s.pid.to_string();
                    let _ = Command::new("taskkill").args(["/f", "/pid", &pid]).output();
                }
                let h = open(*scm, id, SERVICE_ALL_ACCESS);
                let gone = h.and_then(|h| unsafe { DeleteService(*h) });
                println!("delete {id}: {gone:?}");
            }
        }
    }

    fn make(scm: SC_HANDLE, id: &str, needs: &str) {
        let exe = std::env::current_exe().unwrap();
        let needs: Vec<u16> = needs.encode_utf16().chain([0, 0]).collect();
        let made = unsafe {
            CreateServiceW(
                scm,
                &HSTRING::from(id),
                &HSTRING::from(format!("{id}\u{202e}  name")),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                &HSTRING::from(format!("\"{}\" {CHILD}", exe.display())),
                None,
                None,
                PCWSTR(needs.as_ptr()),
                None,
                None,
            )
        };
        drop(unsafe { Owned::new(made.unwrap()) });
    }

    const CHILD: &str = "--ignored --exact system::services::tests::service_child";

    fn runs(ids: [&str; 3]) -> [Run; 3] {
        let all = list().unwrap();
        ids.map(|id| pick(&all, id).unwrap().run)
    }

    #[test]
    #[ignore = "needs admin; makes services with test names"]
    fn admin_service_start_stop() {
        if !is_elevated() {
            println!("skipped: needs administrator rights");
            return;
        }
        let id = |what: &str| format!("TaskControl.Test.{}.{what}", std::process::id());
        let (main, near, far, deaf) = (id("Main"), id("Near"), id("Far"), id("Deaf"));
        let three = [&*main, &*near, &*far];
        let mut made = Made(Vec::new());
        let scm = unsafe { Owned::new(OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS).unwrap()) };
        for (id, needs) in [(&main, ""), (&near, &*main), (&far, &*near), (&deaf, "")] {
            make(*scm, id, needs);
            made.0.push(id.clone());
        }
        let all = list().unwrap();
        let s = pick(&all, &main).unwrap();
        assert_eq!((s.run, s.care, s.start), (Run::Stopped, Care::Free, 3));
        assert_eq!((s.pid, s.can_stop, s.driver), (0, false, false));
        assert_eq!(s.name, format!("{main} name"));
        assert!(s.path.ends_with(CHILD));
        assert_eq!(stop(&main, false), Ok(()));

        // Windows starts what a service needs. The other way round it is up to us.
        let begun = Instant::now();
        assert_eq!(start(&far), Ok(()));
        println!("started three in {:?}", begun.elapsed());
        assert_eq!(runs(three), [Run::Running; 3]);
        assert_eq!(start(&far), Ok(()));
        let first = dependents(&main).unwrap();
        println!("to stop first: {first:?}");
        assert!(first.iter().map(|d| &d.0).eq([&far, &near]));
        let text = stop(&main, false).unwrap_err();
        println!("{text}");
        assert!(text.contains(&near) && text.contains(&far));
        assert_eq!(runs(three), [Run::Running; 3]);
        let begun = Instant::now();
        assert_eq!(stop(&main, true), Ok(()));
        println!("stopped three in {:?}", begun.elapsed());
        assert_eq!(runs(three), [Run::Stopped; 3]);

        // One that does not answer holds up neither the list nor other services.
        assert_eq!(start(&deaf), Ok(()));
        let (begun, other) = (Instant::now(), deaf.clone());
        let stopping = std::thread::spawn(move || (stop(&other, false), begun.elapsed()));
        std::thread::sleep(Duration::from_secs(1));
        let text = stop(&deaf, false).unwrap_err();
        assert!(text.contains("still being"), "{text}");
        let begun = Instant::now();
        assert_eq!((start(&main), stop(&main, false)), (Ok(()), Ok(())));
        println!("another one meanwhile: {:?}", begun.elapsed());
        let mut slowest = Duration::ZERO;
        while !stopping.is_finished() {
            let begun = Instant::now();
            list().unwrap();
            slowest = slowest.max(begun.elapsed());
            std::thread::sleep(Duration::from_millis(100));
        }
        let (answer, took) = stopping.join().unwrap();
        println!("deaf: {answer:?} after {took:?}; slowest list meanwhile {slowest:?}");
        assert!(answer.is_err() && took < LIMIT + Duration::from_secs(3));
        assert!(slowest < Duration::from_secs(3));

        let (kind, error) = (
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            SERVICE_ERROR(SERVICE_NO_CHANGE),
        );
        unsafe {
            let h = open(*scm, &main, SERVICE_ALL_ACCESS).unwrap();
            let off = SERVICE_DISABLED;
            ChangeServiceConfigW(
                *h, kind, off, error, None, None, None, None, None, None, None,
            )
            .unwrap();
        }
        let text = start(&main).unwrap_err();
        assert!(text.contains("is disabled"), "{text}");
        let all = list().unwrap();
        let s = pick(&all, &main).unwrap();
        assert_eq!((s.run, s.start), (Run::Stopped, SERVICE_DISABLED.0));
    }
}
