//! Kernel trace sessions: network bytes per process ID, and disk bytes per thread and disk. T7.
//!
//! Each is a real-time system logger session with one flag enabled. A consumer thread sits in
//! `ProcessTrace` and adds every event into a map that the recorder drains once per second. Needs
//! administrator rights; `start` returns `Err` without them.
//!
//! The disks have a session of their own: many small reads can fill its buffers, which must not cost
//! network events, and it can be switched off alone. Windows has 8 places for such sessions.
//!
//! The frames of a game (`frames.rs`) and the stutter check (`stutter.rs`) are sources too, each with
//! a state of its own. A session outlives its process: `stop_all` ends whatever is left.

use std::collections::HashMap;
use std::hash::Hash;
use std::mem::size_of;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use windows::core::{Error, Result, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_WMI_INSTANCE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, OpenTraceW, ProcessTrace, QueryAllTracesW, StartTraceW,
    CONTROLTRACE_HANDLE, EVENT_RECORD, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_CONTROL_STOP,
    EVENT_TRACE_FLAG, EVENT_TRACE_FLAG_DISK_IO, EVENT_TRACE_FLAG_NETWORK_TCPIP,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE,
    EVENT_TRACE_SYSTEM_LOGGER_MODE, PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_RAW_TIMESTAMP, PROCESS_TRACE_MODE_REAL_TIME, WNODE_FLAG_TRACED_GUID,
};

/// Names a session. Tests have names of their own: run as administrator, they would otherwise stop the
/// sessions of a running Task Control.
macro_rules! session_name {
    ($name:literal, $test:literal) => {
        if cfg!(test) {
            windows::core::w!($test)
        } else {
            windows::core::w!($name)
        }
    };
}
pub(crate) use session_name;

/// The same for its ID, which no two sessions may share.
pub(crate) const fn session_guid(id: u128) -> GUID {
    GUID::from_u128(if cfg!(test) { id ^ 1 } else { id })
}

/// What a session counts, and under which key.
pub trait Source: Sized + Send + Sync + 'static {
    type Key: Copy + Eq + Hash + Send + 'static;
    const NAME: PCWSTR;
    const GUID: GUID;
    const FLAG: EVENT_TRACE_FLAG;
    /// What the source keeps besides bytes per key.
    type Extra: Default + Send + Sync;
    const MODE: u32 = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
    /// Time stamps as the performance counter gives them, not in steps of 100 ns.
    const RAW_TIME: bool = false;
    /// Most buffers of 64 KB.
    const BUFFERS: u32 = 64;
    /// Asks the new session for its events, where `FLAG` does not say it all.
    fn set_up(_session: CONTROLTRACE_HANDLE, _extra: &Self::Extra) -> Result<()> {
        Ok(())
    }
    /// Adds an event to `shared`. Runs for every event, so it stays cheap and cannot panic.
    fn count(_shared: &Shared<Self>, _provider: &GUID, _opcode: u8, _data: &[u8]) {}
    /// The same for a source that needs the whole record.
    fn event(shared: &Shared<Self>, rec: &EVENT_RECORD, data: &[u8]) {
        let header = &rec.EventHeader;
        let opcode = header.EventDescriptor.Opcode;
        Self::count(shared, &header.ProviderId, opcode, data);
    }
}

/// Bytes received and sent per process ID.
pub struct Net;
/// Bytes read and written per thread ID and disk number.
pub struct Disk;

pub type NetTrace = Trace<Net>;
pub type DiskTrace = Trace<Disk>;

const DISK_IO: GUID = GUID::from_u128(0x3d6fa8d4_fe05_11d0_9dda_00c04fd7ba7c);
const TCP_IP: GUID = GUID::from_u128(0x9a280ac0_c8e0_11d1_84e2_00c04fb998a2);
const UDP_IP: GUID = GUID::from_u128(0xbf3a50c5_a9c9_4988_a005_2df0b7c80f80);

/// Room for the session name that Windows copies in behind the properties.
const NAME_SPACE: usize = 128;
/// Most keys kept between two drains. Windows reuses IDs, so a sane consumer never gets
/// near this; it only stops the map growing for ever when nobody drains.
const MAX_KEYS: usize = 16_384;
/// `Shared::exit` while the consumer thread is still inside `ProcessTrace`.
const RUNNING: u32 = u32::MAX;
/// What `OpenTraceW` returns on failure in a 64-bit process.
const INVALID_TRACE: u64 = u64::MAX;

/// `EVENT_TRACE_PROPERTIES` followed by the space for the session name.
#[repr(C)]
struct Props {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; NAME_SPACE],
}

fn props<S: Source>() -> Props {
    let mut p = EVENT_TRACE_PROPERTIES::default();
    p.Wnode.BufferSize = size_of::<Props>() as u32;
    p.Wnode.Guid = S::GUID;
    p.Wnode.ClientContext = 1; // timestamps from the performance counter
    p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    // Buffers are non-paged kernel memory. A send or receive event is about 64 bytes (88 for
    // IPv6, and for a disk), so one 64 KB buffer holds about 1000 of them and is handed to the consumer as soon as
    // it is full. The minimum keeps an idle PC at 128 KB (Windows may raise it to its own floor,
    // since system loggers buffer per processor). The maximum is what a burst may use while the
    // consumer catches up: worst case 64 x 64 KB = 4 MiB. Events beyond that are dropped by
    // Windows and reported by `lost`. A source that expects more says so in `BUFFERS`.
    p.BufferSize = 64; // KB
    p.MinimumBuffers = 2;
    p.MaximumBuffers = S::BUFFERS;
    p.LogFileMode = S::MODE;
    p.FlushTimer = 1; // seconds
    p.EnableFlags = S::FLAG;
    p.LogFileNameOffset = 0;
    p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    Props {
        p,
        name: [0; NAME_SPACE],
    }
}

/// Current properties of a session, by handle or by name (the other one is null or zero).
fn query<S: Source>(
    session: CONTROLTRACE_HANDLE,
    name: PCWSTR,
) -> std::result::Result<EVENT_TRACE_PROPERTIES, WIN32_ERROR> {
    let mut p = props::<S>();
    // SAFETY: `p` is a properties buffer of the size it states, with room for the name.
    let rc = unsafe { ControlTraceW(session, name, &mut p.p, EVENT_TRACE_CONTROL_QUERY) };
    if rc == WIN32_ERROR(0) {
        Ok(p.p)
    } else {
        Err(rc)
    }
}

/// Bytes per key: received and sent, or read and written.
type Bytes<K> = Mutex<HashMap<K, (u64, u64)>>;

/// State shared with the consumer thread and its callback.
pub struct Shared<S: Source> {
    pub extra: S::Extra,
    map: Bytes<S::Key>,
    /// Events counted since the last call of `events`.
    events: AtomicU32,
    /// `RUNNING`, or the result of `ProcessTrace` once the consumer thread is over.
    exit: AtomicU32,
    /// Bytes left out because they never left the PC. Kept only so that the live tests, which
    /// can only make loopback traffic, can see that their events arrived.
    #[cfg(test)]
    skipped: Bytes<S::Key>,
}

impl<S: Source> Shared<S> {
    #[cfg(test)]
    pub(crate) fn new() -> Shared<S> {
        Shared::with(S::Extra::default())
    }

    fn with(extra: S::Extra) -> Shared<S> {
        Shared {
            extra,
            map: Mutex::new(HashMap::new()),
            events: AtomicU32::new(0),
            exit: AtomicU32::new(RUNNING),
            #[cfg(test)]
            skipped: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn add(&self, key: S::Key, size: u32, second: bool) {
        self.events.fetch_add(1, Ordering::Relaxed);
        add_to(&self.map, key, size, second);
    }
}

/// `second`: sent or written.
fn add_to<K: Eq + Hash>(map: &Bytes<K>, key: K, size: u32, second: bool) {
    // A poisoned lock still holds a usable map, and this must never panic.
    let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
    if map.len() >= MAX_KEYS && !map.contains_key(&key) {
        return; // nobody is draining: drop new keys instead of growing
    }
    let e = map.entry(key).or_default();
    let n = if second { &mut e.1 } else { &mut e.0 };
    *n = n.saturating_add(u64::from(size));
}

/// True when the event's traffic stays inside this PC: an address is loopback (127.0.0.0/8, ::1,
/// or 127.0.0.0/8 mapped into IPv6), or both addresses are the same, as when a program talks to
/// the PC's own LAN address. The adapter counters behind the network total never see such
/// traffic, so counting it would let one app show more than the whole PC.
///
/// The destination address follows the process ID and size, then the source address, both in
/// network byte order. Data too short to hold them is not local: the event counts.
fn local(v6: bool, data: &[u8]) -> bool {
    const MAPPED: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];
    const LOOPBACK6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    if v6 {
        let (Some(d), Some(s)) = (data.get(8..24), data.get(24..40)) else {
            return false;
        };
        let lo = |a: &[u8]| a == LOOPBACK6 || (a[..12] == MAPPED && a[12] == 127);
        lo(d) || lo(s) || d == s
    } else {
        let (Some(d), Some(s)) = (data.get(8..12), data.get(12..16)) else {
            return false;
        };
        d[0] == 127 || s[0] == 127 || d == s
    }
}

/// (process ID, size, sent, stays inside this PC) of a TCP or UDP send or receive event; `None`
/// for everything else.
///
/// All eight events (TCP and UDP, IPv4 and IPv6, send and receive) start with the process ID as
/// u32 and the transfer size as u32. Opcodes 10 and 26 are sent, 11 and 27 received; 26 and 27
/// are the IPv6 forms.
fn parse(provider: &GUID, opcode: u8, data: &[u8]) -> Option<(u32, u32, bool, bool)> {
    let (sent, v6) = match opcode {
        10 => (true, false),
        11 => (false, false),
        26 => (true, true),
        27 => (false, true),
        _ => return None,
    };
    if *provider != TCP_IP && *provider != UDP_IP {
        return None;
    }
    let pid = u32::from_le_bytes(data.get(0..4)?.try_into().ok()?);
    let size = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    Some((pid, size, sent, local(v6, data)))
}

impl Source for Net {
    type Key = u32;
    type Extra = ();
    const NAME: PCWSTR = session_name!("TaskControl-Kernel", "TaskControl-Test-Kernel");
    const GUID: GUID = session_guid(0x6f0c2b1e_7a54_4d3b_9c1f_5e2a8d47b3a6);
    const FLAG: EVENT_TRACE_FLAG = EVENT_TRACE_FLAG_NETWORK_TCPIP;

    fn count(shared: &Shared<Net>, provider: &GUID, opcode: u8, data: &[u8]) {
        let Some((pid, size, sent, local)) = parse(provider, opcode, data) else {
            return;
        };
        if !local {
            shared.add(pid, size, sent);
        }
        #[cfg(test)]
        if local {
            add_to(&shared.skipped, pid, size, sent);
        }
    }
}

/// (thread ID, disk number, size, written) of a finished disk read or write; `None` for everything
/// else.
///
/// The data is `DiskIo_TypeGroup1` as Microsoft documents it, with pointers of 8 bytes: disk number,
/// flags, size and a reserved u32, then offset, file and request, the response time, and at 48 the
/// thread that asked for it (since Windows 8). The event is written when the disk is done, by
/// whatever thread runs then, so the IDs in the header say nothing.
fn parse_disk(provider: &GUID, opcode: u8, data: &[u8]) -> Option<(u32, u32, u32, bool)> {
    let written = match opcode {
        10 => false,
        11 => true,
        _ => return None,
    };
    if *provider != DISK_IO {
        return None;
    }
    let at = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
    // Without a thread the bytes still count: thread 0 is the idle one, which asks for nothing.
    Some((at(48).unwrap_or(0), at(0)?, at(8)?, written))
}

impl Source for Disk {
    type Key = (u32, u32);
    type Extra = ();
    const NAME: PCWSTR = session_name!("TaskControl-Disk", "TaskControl-Test-Disk");
    const GUID: GUID = session_guid(0x2d9b64f7_51c8_4e0a_8b7d_c3f1a06e92d4);
    const FLAG: EVENT_TRACE_FLAG = EVENT_TRACE_FLAG_DISK_IO;

    fn count(shared: &Shared<Disk>, provider: &GUID, opcode: u8, data: &[u8]) {
        if let Some((thread, disk, size, written)) = parse_disk(provider, opcode, data) {
            shared.add((thread, disk), size, written);
        }
    }
}

/// Runs on the consumer thread for every event of the session, so it stays cheap and cannot panic.
pub(crate) unsafe extern "system" fn on_event<S: Source>(record: *mut EVENT_RECORD) {
    // SAFETY: Windows passes a record valid for this call; `UserContext` is the `Shared` that the
    // consumer thread keeps alive for as long as `ProcessTrace` runs.
    let Some(rec) = (unsafe { record.as_ref() }) else {
        return;
    };
    let Some(shared) = (unsafe { rec.UserContext.cast::<Shared<S>>().as_ref() }) else {
        return;
    };
    if rec.UserData.is_null() {
        return;
    }
    // SAFETY: `UserData` is valid for `UserDataLength` bytes; `event` checks the length.
    let data = unsafe {
        std::slice::from_raw_parts(rec.UserData.cast::<u8>(), usize::from(rec.UserDataLength))
    };
    S::event(shared, rec, data);
}

/// Keeps the `OpenTraceW` input alive on the consumer thread. It only holds pointers to statics
/// and to the `Shared` that the same thread owns.
struct LogFile(Box<EVENT_TRACE_LOGFILEW>);
// SAFETY: see above; nothing in it is tied to the thread that built it.
unsafe impl Send for LogFile {}

pub struct Trace<S: Source> {
    session: CONTROLTRACE_HANDLE,
    trace: PROCESSTRACE_HANDLE,
    shared: Arc<Shared<S>>,
    thread: Option<JoinHandle<()>>,
    /// The session's lost count at the last call of `lost`.
    lost_seen: AtomicU32,
}

impl<S: Source> Trace<S> {
    /// Stops any orphaned session, then starts the session and its consumer thread.
    pub fn start() -> Result<Trace<S>> {
        Self::start_with(S::Extra::default())
    }

    pub fn start_with(extra: S::Extra) -> Result<Trace<S>> {
        Self::stop_orphan()?;
        let mut session = CONTROLTRACE_HANDLE::default();
        let mut p = props::<S>();
        // SAFETY: `p` is a properties buffer of the size it states, with room for the name.
        let mut rc = unsafe { StartTraceW(&mut session, S::NAME, &mut p.p) };
        if rc == ERROR_ALREADY_EXISTS {
            Self::stop_orphan()?;
            p = props::<S>();
            rc = unsafe { StartTraceW(&mut session, S::NAME, &mut p.p) };
        }
        rc.ok()?;

        // From here on, dropping `this` stops the session and frees whatever was set up.
        let mut this = Trace {
            session,
            trace: PROCESSTRACE_HANDLE {
                Value: INVALID_TRACE,
            },
            shared: Arc::new(Shared::with(extra)),
            thread: None,
            lost_seen: AtomicU32::new(0),
        };
        S::set_up(session, &this.shared.extra)?;

        let mut log = LogFile(Box::default());
        log.0.LoggerName = PWSTR(S::NAME.as_ptr().cast_mut());
        let raw = if S::RAW_TIME {
            PROCESS_TRACE_MODE_RAW_TIMESTAMP
        } else {
            0
        };
        log.0.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | raw;
        log.0.Anonymous2.EventRecordCallback = Some(on_event::<S>);
        log.0.Context = Arc::as_ptr(&this.shared).cast_mut().cast();
        // SAFETY: `log` is fully set up and outlives the call.
        this.trace = unsafe { OpenTraceW(&mut *log.0) };
        if this.trace.Value == INVALID_TRACE {
            return Err(Error::from_thread());
        }

        let (trace, shared) = (this.trace, this.shared.clone());
        let consumer = move || {
            // SAFETY: the handle stays open until `Drop`, which joins this thread.
            // Blocks until the session stops or `Drop` closes the handle.
            let rc = unsafe { ProcessTrace(&[trace], None, None) };
            shared.exit.store(rc.0, Ordering::Release);
            drop(log);
        };
        this.thread = Some(
            std::thread::Builder::new()
                .name("trace".into())
                .spawn(consumer)?,
        );
        Ok(this)
    }

    /// Key and bytes (received and sent, or read and written) since the last call.
    pub fn drain(&self) -> Vec<(S::Key, u64, u64)> {
        let mut map = self
            .shared
            .map
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.drain().map(|(key, (a, b))| (key, a, b)).collect()
    }

    pub fn extra(&self) -> &S::Extra {
        &self.shared.extra
    }

    /// Events counted since the last call.
    pub fn events(&self) -> u32 {
        self.shared.events.swap(0, Ordering::Relaxed)
    }

    /// False once the consumer thread has ended by itself: another tool or Windows stopped the
    /// session. Nothing is counted any more, so the caller must treat network bytes as unknown
    /// (not zero), drop this value and call `start` again.
    pub fn is_running(&self) -> bool {
        self.shared.exit.load(Ordering::Acquire) == RUNNING
    }

    /// Events plus whole buffers that Windows dropped since the last call, because the buffers
    /// were full. Not zero means the bytes drained for this interval are too low. `None` when the
    /// session cannot be asked (it has ended, or the query failed): then nothing is known.
    ///
    /// Cost: one `ControlTraceW` query, which is one system call on a 376-byte stack buffer, with
    /// no allocation and no lock of ours. Meant to be called once per drain.
    pub fn lost(&self) -> Option<u32> {
        if !self.is_running() {
            return None; // the handle value may already belong to somebody else's session
        }
        let p = query::<S>(self.session, PCWSTR::null()).ok()?;
        let total = p.EventsLost.wrapping_add(p.RealTimeBuffersLost);
        Some(total.wrapping_sub(self.lost_seen.swap(total, Ordering::Relaxed)))
    }

    /// Stops the session and waits for the consumer thread. Dropping does the same.
    pub fn stop(self) {}

    /// Stops a session left by an earlier run. A missing session is success.
    pub fn stop_orphan() -> Result<()> {
        let mut p = props::<S>();
        // SAFETY: `p` is a properties buffer of the size it states.
        let rc = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                S::NAME,
                &mut p.p,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        if rc == ERROR_WMI_INSTANCE_NOT_FOUND {
            return Ok(());
        }
        rc.ok()
    }
}

impl<S: Source> Drop for Trace<S> {
    fn drop(&mut self) {
        // A consumer that ended cleanly means our session is already gone, and its handle value
        // may by now belong to a newer session of the same name: leave that one alone.
        if self.shared.exit.load(Ordering::Acquire) != WIN32_ERROR(0).0 {
            let mut p = props::<S>();
            // SAFETY: `p` is a properties buffer of the size it states. The result does not
            // matter: the session is either stopped now or was already gone.
            let _ = unsafe {
                ControlTraceW(
                    self.session,
                    PCWSTR::null(),
                    &mut p.p,
                    EVENT_TRACE_CONTROL_STOP,
                )
            };
        }
        if self.trace.Value != INVALID_TRACE {
            // Also ends `ProcessTrace` if the stop above failed, so the join cannot hang.
            // SAFETY: the handle came from `OpenTraceW` and is closed only here.
            let _ = unsafe { CloseTrace(self.trace) };
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Ends every session of ours that an earlier copy, or this one in a crash, has left. Each one goes
/// on collecting until the PC restarts otherwise.
pub fn stop_all() {
    let _ = NetTrace::stop_orphan();
    let _ = DiskTrace::stop_orphan();
    crate::frames::clean_up();
    crate::stutter::clean_up();
}

/// The names of the system loggers that run now: Windows has 8 places for them.
pub fn system_loggers() -> Vec<String> {
    const MOST: usize = 64;
    let mut all: Vec<Props> = (0..MOST)
        .map(|_| {
            let mut p = props::<Net>();
            p.p = EVENT_TRACE_PROPERTIES::default();
            p.p.Wnode.BufferSize = size_of::<Props>() as u32;
            p.p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
            p
        })
        .collect();
    // The names of files are not wanted, and are left out without a place for them.
    let mut list: Vec<_> = all.iter_mut().map(|p| (&raw mut *p).cast()).collect();
    let mut n = 0;
    // SAFETY: each pointer leads to a buffer of the size it states, with room for the name.
    let _ = unsafe { QueryAllTracesW(&mut list, &mut n) };
    all.iter()
        .take(n as usize)
        .filter(|p| p.p.LogFileMode & EVENT_TRACE_SYSTEM_LOGGER_MODE != 0)
        .map(|p| {
            let len = p.name.iter().position(|c| *c == 0).unwrap_or(NAME_SPACE);
            String::from_utf16_lossy(&p.name[..len])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use std::time::{Duration, Instant};

    /// Process ID, size, then filler: as addresses, two different remote ones.
    fn payload(pid: u32, size: u32, extra: usize) -> Vec<u8> {
        let mut v = pid.to_le_bytes().to_vec();
        v.extend(size.to_le_bytes());
        v.extend((0..extra).map(|i| 0x20 + i as u8));
        v
    }

    /// An event as Windows lays it out: process ID, size, destination, source, then the ports,
    /// sequence number and connection ID (12 bytes).
    fn event(dst: std::net::IpAddr, src: std::net::IpAddr) -> Vec<u8> {
        use std::net::IpAddr::{V4, V6};
        let mut v = payload(1, 100, 0);
        for a in [dst, src] {
            match a {
                V4(a) => v.extend(a.octets()),
                V6(a) => v.extend(a.octets()),
            }
        }
        v.extend([0u8; 12]);
        v
    }

    /// Whether an event between these two addresses is left out, checked in both directions.
    fn is_local(a: &str, b: &str) -> bool {
        let (a, b): (std::net::IpAddr, std::net::IpAddr) = (a.parse().unwrap(), b.parse().unwrap());
        assert_eq!(a.is_ipv6(), b.is_ipv6());
        let (send, recv) = if a.is_ipv6() { (26, 27) } else { (10, 11) };
        let one = parse(&TCP_IP, send, &event(a, b)).unwrap().3;
        for (opcode, data) in [
            (recv, event(a, b)),
            (send, event(b, a)),
            (recv, event(b, a)),
        ] {
            assert_eq!(parse(&UDP_IP, opcode, &data).unwrap().3, one, "{a} {b}");
        }
        one
    }

    fn shared() -> Shared<Net> {
        Shared::new()
    }

    #[test]
    fn event_helper_has_the_sizes_windows_uses() {
        assert_eq!(
            event("1.2.3.4".parse().unwrap(), "5.6.7.8".parse().unwrap()).len(),
            28
        );
        assert_eq!(
            event("::2".parse().unwrap(), "::3".parse().unwrap()).len(),
            52
        );
    }

    #[test]
    fn remote_traffic_counts() {
        assert!(!is_local("192.168.1.20", "142.250.74.14"));
        assert!(!is_local("192.168.1.20", "192.168.1.1"));
        assert!(!is_local("10.0.0.5", "10.0.0.6"));
        assert!(!is_local("192.168.1.20", "128.0.0.1")); // 127 only in the first octet counts
        assert!(!is_local("192.168.1.127", "1.127.0.1"));
        assert!(!is_local("0.0.0.0", "192.168.1.255")); // a send from an unbound socket
        assert!(!is_local("2a00:1450:4001:81b::200e", "2001:db8::1234"));
        assert!(!is_local("fe80::1", "fe80::2"));
        assert!(!is_local("::2", "::3")); // close to ::1 but not it
        assert!(!is_local("::ffff:192.168.1.20", "::ffff:8.8.8.8"));
        assert!(!is_local("::fffe:127.0.0.1", "2001:db8::1")); // not the mapped prefix
    }

    #[test]
    fn loopback_and_same_address_traffic_is_left_out() {
        assert!(is_local("127.0.0.1", "127.0.0.1"));
        assert!(is_local("127.0.0.1", "192.168.1.20")); // one side is enough
        assert!(is_local("127.255.255.254", "10.0.0.5")); // all of 127.0.0.0/8
        assert!(is_local("192.168.1.20", "192.168.1.20")); // the PC's own LAN address
        assert!(is_local("::1", "::1"));
        assert!(is_local("::1", "2001:db8::1"));
        assert!(is_local("::ffff:127.0.0.1", "::ffff:192.168.1.20"));
        assert!(is_local("::ffff:127.9.8.7", "2001:db8::1"));
        assert!(is_local("2001:db8::1234", "2001:db8::1234"));
        assert!(is_local("fe80::1", "fe80::1"));
    }

    #[test]
    fn data_too_short_for_the_addresses_counts() {
        let lo4 = event("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap());
        let lo6 = event("::1".parse().unwrap(), "::1".parse().unwrap());
        for len in 8..16 {
            assert_eq!(
                parse(&TCP_IP, 10, &lo4[..len]),
                Some((1, 100, true, false)),
                "{len}"
            );
        }
        for len in 8..40 {
            assert_eq!(
                parse(&TCP_IP, 27, &lo6[..len]),
                Some((1, 100, false, false)),
                "{len}"
            );
        }
        assert_eq!(parse(&TCP_IP, 10, &lo4[..16]), Some((1, 100, true, true)));
        assert_eq!(parse(&TCP_IP, 27, &lo6[..40]), Some((1, 100, false, true)));
    }

    #[test]
    fn parse_reads_pid_and_size_of_send_and_receive() {
        let v4 = payload(1234, 1460, 20); // WMI_TCPIP_V4 is 28 bytes
        let v6 = payload(77, 9000, 44); // WMI_TCPIP_V6 is 52 bytes
        assert_eq!(parse(&TCP_IP, 10, &v4), Some((1234, 1460, true, false)));
        assert_eq!(parse(&TCP_IP, 11, &v4), Some((1234, 1460, false, false)));
        assert_eq!(parse(&TCP_IP, 26, &v6), Some((77, 9000, true, false)));
        assert_eq!(parse(&TCP_IP, 27, &v6), Some((77, 9000, false, false)));
        assert_eq!(parse(&UDP_IP, 10, &v4), Some((1234, 1460, true, false)));
        assert_eq!(parse(&UDP_IP, 27, &v6), Some((77, 9000, false, false)));
        assert_eq!(
            parse(&TCP_IP, 11, &v4[..8]),
            Some((1234, 1460, false, false))
        );
    }

    #[test]
    fn parse_rejects_short_data_other_opcodes_and_other_providers() {
        let v4 = payload(1234, 1460, 20);
        for len in 0..8 {
            assert_eq!(parse(&TCP_IP, 10, &v4[..len]), None, "length {len}");
        }
        // Connect, disconnect, retransmit, accept, reconnect, fail, copy and their IPv6 forms.
        for opcode in (0..=255u8).filter(|o| ![10, 11, 26, 27].contains(o)) {
            assert_eq!(parse(&TCP_IP, opcode, &v4), None, "opcode {opcode}");
        }
        assert_eq!(parse(&DISK_IO, 10, &v4), None);
        assert_eq!(parse(&GUID::zeroed(), 11, &v4), None);
    }

    #[test]
    fn add_sums_per_process_and_direction_without_overflow() {
        let s = shared();
        s.add(1, 100, true);
        s.add(1, 50, true);
        s.add(1, 7, false);
        s.add(2, u32::MAX, false);
        s.map.lock().unwrap().insert(3, (u64::MAX - 1, 0));
        s.add(3, 10, false);
        let map = s.map.lock().unwrap();
        assert_eq!(map[&1], (7, 150));
        assert_eq!(map[&2], (u64::from(u32::MAX), 0));
        assert_eq!(map[&3], (u64::MAX, 0));
    }

    #[test]
    fn map_stops_growing_when_nobody_drains() {
        let s = shared();
        for pid in 0..(MAX_KEYS as u32 + 500) {
            s.add(pid, 1, true);
        }
        assert_eq!(s.map.lock().unwrap().len(), MAX_KEYS);
        // Known process IDs still count; new ones are dropped.
        s.add(0, 5, true);
        s.add(u32::MAX, 5, true);
        let map = s.map.lock().unwrap();
        assert_eq!(map[&0], (0, 6));
        assert!(!map.contains_key(&u32::MAX));
    }

    #[test]
    fn add_survives_a_poisoned_lock() {
        let s = Arc::new(shared());
        let s2 = s.clone();
        let _ = std::thread::spawn(move || {
            let _guard = s2.map.lock().unwrap();
            panic!("poison the lock on purpose");
        })
        .join();
        assert!(s.map.is_poisoned());
        s.add(9, 3, false);
        assert_eq!(
            s.map.lock().unwrap_or_else(PoisonError::into_inner)[&9],
            (3, 0)
        );
    }

    #[test]
    fn callback_counts_good_events_and_ignores_bad_ones() {
        let s = shared();
        let mut data = payload(4321, 1000, 20);
        let mut rec = EVENT_RECORD::default();
        rec.EventHeader.ProviderId = TCP_IP;
        rec.EventHeader.EventDescriptor.Opcode = 11;
        rec.UserData = data.as_mut_ptr().cast();
        rec.UserDataLength = data.len() as u16;
        rec.UserContext = (&raw const s).cast_mut().cast();
        unsafe {
            on_event::<Net>(&mut rec); // counted
            rec.UserDataLength = 7;
            on_event::<Net>(&mut rec); // too short
            rec.UserDataLength = data.len() as u16;
            rec.UserData = std::ptr::null_mut();
            on_event::<Net>(&mut rec); // no data
            rec.UserData = data.as_mut_ptr().cast();
            rec.UserContext = std::ptr::null_mut();
            on_event::<Net>(&mut rec); // no context
            on_event::<Net>(std::ptr::null_mut()); // no record

            // Loopback: left out of the figures, seen only by the test counter.
            let lo = "127.0.0.1".parse().unwrap();
            let mut local = event(lo, lo);
            rec.UserContext = (&raw const s).cast_mut().cast();
            rec.UserData = local.as_mut_ptr().cast();
            rec.UserDataLength = local.len() as u16;
            on_event::<Net>(&mut rec);
        }
        let map = s.map.lock().unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map[&4321], (1000, 0));
        let skipped = s.skipped.lock().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[&1], (100, 0));
    }

    #[test]
    fn properties_buffer_layout() {
        assert_eq!(size_of::<EVENT_TRACE_PROPERTIES>(), 120);
        assert_eq!(size_of::<Props>(), 376); // the size named in the doc of `lost`
        assert_eq!(
            size_of::<Props>(),
            size_of::<EVENT_TRACE_PROPERTIES>() + 2 * NAME_SPACE
        );
        let p = props::<Net>();
        assert_eq!(p.p.LoggerNameOffset as usize, offset_of!(Props, name));
        assert_eq!(p.p.Wnode.BufferSize as usize, size_of::<Props>());
        assert_eq!(p.p.LogFileNameOffset, 0);
        assert_eq!(p.p.Wnode.Guid, Net::GUID);
        assert_eq!(p.p.Wnode.ClientContext, 1);
        assert_eq!(p.p.Wnode.Flags, 0x0002_0000);
        assert_eq!(p.p.LogFileMode, 0x0000_0100 | 0x0200_0000);
        assert_eq!(p.p.EnableFlags.0, 0x0001_0000);
        assert_eq!(
            (p.p.BufferSize, p.p.MinimumBuffers, p.p.MaximumBuffers),
            (64, 2, 64)
        );
        assert_eq!(p.p.FlushTimer, 1);
        for (name, want) in [
            (Net::NAME, "TaskControl-Test-Kernel"),
            (Disk::NAME, "TaskControl-Test-Disk"),
            (crate::frames::Frames::NAME, "TaskControl-Test-Frames"),
            (crate::frames::probe::Count::NAME, "TaskControl-Test-Count"),
            (crate::stutter::Dpc::NAME, "TaskControl-Test-Stutter"),
        ] {
            let name = unsafe { name.to_string() }.unwrap();
            assert_eq!(name, want);
            assert!(name.encode_utf16().count() < NAME_SPACE); // with its NUL
        }
        let disk = props::<Disk>();
        assert_eq!(disk.p.EnableFlags.0, 0x0000_0100);
        assert_ne!(disk.p.Wnode.Guid, Net::GUID);
    }

    /// `DiskIo_TypeGroup1` as 64-bit Windows lays it out.
    fn disk_event(disk: u32, size: u32, thread: u32) -> Vec<u8> {
        let mut v = Vec::new();
        for n in [disk, 0x6_0043, size, 0xDEAD] {
            v.extend(n.to_le_bytes());
        }
        for n in [
            1u64 << 40,
            0xFFFF_A000_1234_5678,
            0xFFFF_A000_8765_4321,
            900,
        ] {
            v.extend(n.to_le_bytes());
        }
        v.extend(thread.to_le_bytes());
        v
    }

    #[test]
    fn disk_events() {
        let e = disk_event(2, 65_536, 4321);
        assert_eq!(e.len(), 52);
        let read = parse_disk(&DISK_IO, 10, &e);
        assert_eq!(read, Some((4321, 2, 65_536, false)));
        let written = parse_disk(&DISK_IO, 11, &e);
        assert_eq!(written, Some((4321, 2, 65_536, true)));
        // A longer layout of a later Windows is read by what is known of it.
        let long = [&e[..], &[7; 12]].concat();
        assert_eq!(parse_disk(&DISK_IO, 10, &long), read);

        // Cut before the thread is complete, as before Windows 8: the bytes are of nobody known.
        for len in 12..52 {
            let want = Some((0, 2, 65_536, false));
            assert_eq!(parse_disk(&DISK_IO, 10, &e[..len]), want, "{len}");
        }
        for len in 0..12 {
            assert_eq!(parse_disk(&DISK_IO, 10, &e[..len]), None, "{len}");
        }
        // The start of a request, flushes, redirected reads, and events of the driver.
        for opcode in (0..=255u8).filter(|o| ![10, 11].contains(o)) {
            assert_eq!(parse_disk(&DISK_IO, opcode, &e), None, "opcode {opcode}");
        }
        assert_eq!(parse_disk(&TCP_IP, 10, &e), None);

        let s = Shared::<Disk>::new();
        for (opcode, e) in [
            (10, disk_event(0, 4096, 8)),
            (11, disk_event(0, 512, 8)),
            (10, disk_event(1, 100, 8)),
            (10, disk_event(0, 4096, 8)),
            (14, disk_event(0, 4096, 8)),
        ] {
            Disk::count(&s, &DISK_IO, opcode, &e);
        }
        let map = s.map.lock().unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!((map[&(8, 0)], map[&(8, 1)]), ((8192, 512), (100, 0)));
        assert_eq!(s.events.load(Ordering::Relaxed), 4);
    }

    /// Run with: `cargo test --release --lib bench_disk_events -- --ignored --nocapture`
    ///
    /// What one event costs in our callback. Not in it: what the kernel does to write the event and
    /// to hand the buffers over, which needs administrator rights to measure (`admin_disk_load`).
    #[test]
    #[ignore = "speed measurement; run in a release build"]
    fn bench_disk_events() {
        const N: u32 = 2_000_000;
        let s = Shared::<Disk>::new();
        let mut all: Vec<Vec<u8>> = (0..64)
            .map(|i| disk_event(i % 3, 4096, 4 * i + 1000))
            .collect();
        let start = Instant::now();
        for i in 0..N {
            let data = &mut all[i as usize % 64];
            let mut rec = EVENT_RECORD::default();
            rec.EventHeader.ProviderId = DISK_IO;
            rec.EventHeader.EventDescriptor.Opcode = 10;
            rec.UserData = data.as_mut_ptr().cast();
            rec.UserDataLength = data.len() as u16;
            rec.UserContext = (&raw const s).cast_mut().cast();
            unsafe { on_event::<Disk>(&mut rec) };
        }
        let ns = start.elapsed().as_nanos() as f64 / f64::from(N);
        println!(
            "{ns:.0} ns for each event, or {:.2}% of one processor at 20000 a second",
            ns * 0.002
        );
    }

    // The tests below need an admin prompt: cargo test --lib etw -- --ignored --nocapture
    // They only ever start, stop and query the sessions of this file.

    /// The session name is one per machine, so these tests must not overlap.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn wait_until(limit: Duration, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + limit;
        while !done() {
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// Asks Windows by name, so no other program and no display language is involved.
    fn session_listed() -> bool {
        match query::<Net>(CONTROLTRACE_HANDLE::default(), Net::NAME) {
            Ok(_) => true,
            Err(ERROR_WMI_INSTANCE_NOT_FOUND) => false,
            Err(e) => panic!("query by name failed: {e:?}"),
        }
    }

    /// Sends `total` bytes over a loopback TCP pair inside this process, as fast as it can.
    fn loopback(total: u64) -> Duration {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let start = Instant::now();
        let sender = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            let chunk = vec![0x5Au8; 1 << 20];
            let mut left = total;
            while left > 0 {
                let n = left.min(chunk.len() as u64) as usize;
                s.write_all(&chunk[..n]).unwrap();
                left -= n as u64;
            }
        });
        let (mut receiver, _) = listener.accept().unwrap();
        let mut buf = vec![0u8; 1 << 20];
        let mut got = 0u64;
        loop {
            let n = receiver.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got += n as u64;
        }
        sender.join().unwrap();
        assert_eq!(got, total);
        start.elapsed()
    }

    /// (bytes received, bytes sent) for this process after the last buffers arrived: first what
    /// `drain` reports, then what was left out as traffic inside the PC.
    fn counted(trace: &NetTrace) -> [(u64, u64); 2] {
        std::thread::sleep(Duration::from_secs(2)); // the flush timer is 1 s
        let rows = trace.drain();
        let me = std::process::id();
        println!("{} process IDs reported, this one is {me}", rows.len());
        let reported = rows
            .iter()
            .find(|r| r.0 == me)
            .map_or((0, 0), |r| (r.1, r.2));
        let skipped = trace.shared.skipped.lock().unwrap();
        [reported, skipped.get(&me).copied().unwrap_or_default()]
    }

    /// Kernel plus user time of the consumer thread so far.
    fn consumer_cpu<S: Source>(trace: &Trace<S>) -> Duration {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{FILETIME, HANDLE};
        use windows::Win32::System::Threading::GetThreadTimes;

        let thread = HANDLE(trace.thread.as_ref().unwrap().as_raw_handle());
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        unsafe { GetThreadTimes(thread, created, exited, kernel, user) }.unwrap();
        let ticks = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        Duration::from_nanos((ticks(t[2]) + ticks(t[3])) * 100)
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_second_start_takes_over_and_first_consumer_ends() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let first = NetTrace::start().expect("first start");
        assert!(first.is_running());
        let second = NetTrace::start().expect("second start (orphan path)");
        assert!(
            wait_until(Duration::from_secs(10), || !first.is_running()),
            "the first consumer thread did not end"
        );
        first.stop(); // must not take the second session with it
        assert!(second.is_running());
        assert!(session_listed());
        second.stop();
        assert!(!session_listed());
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_loopback_megabyte_is_seen_and_left_out() {
        const MIB: u64 = 1 << 20;
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let trace = NetTrace::start().expect("start");
        loopback(MIB);
        let [reported, (rx, tx)] = counted(&trace);
        assert!(trace.is_running());
        println!("1 MiB sent over loopback: seen received {rx}, sent {tx}; reported {reported:?}");
        trace.stop();
        // This process talks to nobody else, so its reported figure must stay empty.
        assert_eq!(reported, (0, 0), "loopback bytes were reported");
        if rx == 0 && tx == 0 {
            println!("LOOPBACK NOT TRACED");
        } else {
            assert!(rx >= MIB && tx >= MIB, "received {rx}, sent {tx}");
        }
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_fast_two_gibibytes_lose_no_events() {
        const TOTAL: u64 = 2 << 30;
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let trace = NetTrace::start().expect("start");
        assert_eq!(trace.lost(), Some(0));

        let took = loopback(TOTAL);
        let [reported, (rx, tx)] = counted(&trace);
        let cpu = consumer_cpu(&trace);
        let lost = trace.lost();
        let buffers = query::<Net>(trace.session, PCWSTR::null()).map(|p| p.NumberOfBuffers);
        let timer = Instant::now();
        for _ in 0..1000 {
            let _ = trace.lost();
        }
        let per_call = timer.elapsed() / 1000;
        assert!(trace.is_running());
        trace.stop();

        let secs = took.as_secs_f64();
        println!(
            "sent {TOTAL} bytes in {secs:.2} s ({:.0} MiB/s)",
            2048.0 / secs
        );
        println!(
            "seen and left out as loopback: received {rx} ({:.2}%), sent {tx} ({:.2}%)",
            rx as f64 * 100.0 / TOTAL as f64,
            tx as f64 * 100.0 / TOTAL as f64
        );
        println!(
            "reported for this process: received {}, sent {}",
            reported.0, reported.1
        );
        println!("events lost: {lost:?}; session buffers allocated: {buffers:?} of 64 KB");
        println!("consumer thread CPU time: {cpu:?}; one lost() call: {per_call:?}");

        if rx == 0 && tx == 0 {
            println!("LOOPBACK NOT TRACED: nothing above says anything about lost events");
            return;
        }
        assert_eq!(reported, (0, 0), "loopback bytes were reported");
        assert_eq!(lost, Some(0), "Windows dropped events");
        assert!(rx >= TOTAL / 100 * 99, "received {rx} of {TOTAL}");
        assert!(tx >= TOTAL / 100 * 99, "sent {tx} of {TOTAL}");
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_stop_and_drop_remove_the_session() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let trace = NetTrace::start().expect("start");
        assert!(session_listed());
        trace.stop();
        assert!(!session_listed());

        // Many rounds: a leaked session or thread would make a later start fail or hang.
        for _ in 0..20 {
            drop(NetTrace::start().expect("restart"));
        }
        assert!(!session_listed());
        NetTrace::stop_orphan().expect("stopping a missing session is success");
    }

    const NO_BUFFERING: u32 = 0x2000_0000;
    #[repr(align(4096))]
    struct Page([u8; 4096]);

    /// Reads `n` times 4 KB from all over a file of 256 MB past the cache of Windows, with this many
    /// threads. Returns the time taken.
    fn small_reads(n: u32, threads: u32) -> Duration {
        use std::io::Write;
        use std::os::windows::fs::{FileExt, OpenOptionsExt};
        const SIZE: u64 = 256 << 20;

        let path = std::env::temp_dir().join(format!("taskcontrol-io-{}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        let part = vec![0x5Au8; 1 << 20];
        for _ in 0..SIZE >> 20 {
            f.write_all(&part).unwrap();
        }
        f.sync_all().unwrap();
        drop(f);
        let start = Instant::now();
        std::thread::scope(|s| {
            for k in 0..threads {
                let path = &path;
                s.spawn(move || {
                    let mut open = std::fs::OpenOptions::new();
                    let f = open
                        .read(true)
                        .custom_flags(NO_BUFFERING)
                        .open(path)
                        .unwrap();
                    let mut page = Page([0; 4096]);
                    for i in 0..n / threads {
                        let at = u64::from(i * 7919 + k * 104_729) % (SIZE / 4096) * 4096;
                        assert_eq!(f.seek_read(&mut page.0, at).unwrap(), 4096);
                    }
                });
            }
        });
        let took = start.elapsed();
        let _ = std::fs::remove_file(&path);
        took
    }

    /// The layout and the thread IDs are right on this Windows, and what it all costs: at rest, and
    /// under many small reads. A network session at the same time loses nothing.
    #[test]
    #[ignore = "needs admin"]
    fn admin_disk_load() {
        const N: u32 = 100_000;
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let net = NetTrace::start().expect("network session");
        let without = small_reads(N, 8);
        let trace = DiskTrace::start().expect("a session beside the one of the network");
        let _ = net.lost();

        let from = consumer_cpu(&trace);
        std::thread::sleep(Duration::from_secs(5));
        let rest = trace.events();
        println!(
            "at rest: {} events a second, consumer {:?} in 5 s",
            rest / 5,
            consumer_cpu(&trace) - from
        );
        assert_eq!(trace.lost(), Some(0));
        trace.drain();

        // By this thread, which is still there afterwards.
        let path = std::env::temp_dir().join(format!("taskcontrol-w-{}", std::process::id()));
        let me = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        {
            use std::io::Write;
            use std::os::windows::fs::OpenOptionsExt;
            // Past the cache, so that this thread and not one of the system asks the disk.
            let mut open = std::fs::OpenOptions::new();
            open.write(true).create(true).custom_flags(NO_BUFFERING);
            let mut f = open.open(&path).unwrap();
            for _ in 0..2048 {
                f.write_all(&Page([1; 4096]).0).unwrap();
            }
        }
        let _ = std::fs::remove_file(&path);
        std::thread::sleep(Duration::from_secs(2));
        let rows = trace.drain();
        let mine: u64 = rows.iter().filter(|r| r.0 .0 == me).map(|r| r.2).sum();
        println!(
            "8 MiB written by this thread: {mine} seen in {} rows",
            rows.len()
        );
        assert!((8 << 20..16 << 20).contains(&mine), "{mine}");
        assert!(
            rows.iter().all(|r| r.0 .1 < 32),
            "a disk number that is none"
        );

        trace.events();
        let from = consumer_cpu(&trace);
        let with = small_reads(N, 8);
        std::thread::sleep(Duration::from_secs(2));
        let (events, cpu) = (trace.events(), consumer_cpu(&trace) - from);
        let net_lost = net.lost();
        println!(
            "{N} reads of 4 KB: {without:?} without and {with:?} with the session, {:.0} a second",
            f64::from(N) / with.as_secs_f64()
        );
        println!(
            "{events} events, consumer {cpu:?}, or {:.0} ns each; lost {:?}, network lost {:?}",
            cpu.as_nanos() as f64 / f64::from(events.max(1)),
            trace.lost(),
            net_lost
        );
        assert!(events >= N / 2, "{events}");
        assert_eq!(net_lost, Some(0), "the network session lost events");
        drop(trace);
        DiskTrace::stop_orphan().expect("stopping a missing session is success");
        assert!(net.is_running());
    }
}
