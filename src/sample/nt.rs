//! Raw process snapshot. T4.

use std::mem::{offset_of, size_of};

use windows::core::{Error, Result};
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{
    ERROR_INVALID_DATA, HANDLE, NTSTATUS, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

use crate::model::ProcKey;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcRaw {
    pub key: ProcKey,
    /// ID the parent had when this process started; a newer process may hold it by now.
    pub parent: u32,
    pub image: String,
    pub cpu_100ns: u64,
    pub mem_kb: u64,
    /// Disk bytes read since the process started. `None` if the kernel gives no disk counters.
    pub read: Option<u64>,
    pub write: Option<u64>,
    pub threads: u32,
    pub handles: u32,
    /// 4, 6, 8, 10, 13 or 24 for the priority classes from Low to Realtime.
    pub base_priority: i32,
}

/// `SYSTEM_PROCESS_INFORMATION` on x64, without its thread array.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // most fields only fix the layout
pub struct Spi {
    pub next: u32,
    pub threads: u32,
    pub ws_private: u64,
    pub hard_faults: u32,
    pub threads_hwm: u32,
    pub cycles: u64,
    pub create_time: i64,
    pub user_time: i64,
    pub kernel_time: i64,
    pub image_name: UNICODE_STRING,
    pub base_priority: i32,
    pub pid: usize,
    pub parent: usize,
    pub handles: u32,
    pub session: u32,
    pub key: usize,
    pub peak_vsize: usize,
    pub vsize: usize,
    pub page_faults: u32,
    pub peak_ws: usize,
    pub ws: usize,
    pub q: [usize; 4],
    pub pagefile: usize,
    pub peak_pagefile: usize,
    pub private_pages: usize,
    pub read_ops: i64,
    pub write_ops: i64,
    pub other_ops: i64,
    /// Every kind of I/O, network included, so not used for disk.
    pub read_bytes: i64,
    pub write_bytes: i64,
    pub other_bytes: i64,
}

/// `SYSTEM_THREAD_INFORMATION`: one per thread, after `Spi`.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Thread {
    kernel_time: i64,
    user_time: i64,
    create_time: i64,
    wait_time: u32,
    start_address: usize,
    /// Process ID and thread ID.
    client_id: [usize; 2],
    priority: i32,
    base_priority: i32,
    context_switches: u32,
    state: u32,
    wait_reason: u32,
}

/// `PROCESS_DISK_COUNTERS`: the start of `SYSTEM_PROCESS_INFORMATION_EXTENSION`, which follows the
/// threads since Windows 10 1709. Real disk bytes, for every process, without admin rights.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct DiskCounters {
    bytes_read: u64,
    bytes_written: u64,
    read_ops: u64,
    write_ops: u64,
    flush_ops: u64,
}

const MAX_ENTRIES: usize = 100_000;
const MAX_BUF_BYTES: usize = 256 << 20;

/// Never seen so far: for whoever looks for the mistake, in English.
fn bad(what: &str) -> Error {
    Error::new(ERROR_INVALID_DATA.to_hresult(), what)
}

/// Copies a `T` out of `bytes` at `off`, or `None` if it does not fit. `T` must be valid for any bits.
fn read_at<T: Copy>(bytes: &[u8], off: usize) -> Option<T> {
    if off.checked_add(size_of::<T>())? > bytes.len() {
        return None;
    }
    // SAFETY: the range was checked, and the read does not need alignment.
    Some(unsafe { bytes.as_ptr().add(off).cast::<T>().read_unaligned() })
}

/// Where the disk counters of the record at `off..end` are.
fn ext_at(off: usize, threads: u32) -> usize {
    off + size_of::<Spi>() + threads as usize * size_of::<Thread>()
}

/// Threads that could run and wait for a processor. Those of low priority are left out: they are
/// meant to wait.
fn ready(bytes: &[u8]) -> u32 {
    const READY: [u32; 2] = [1, 7]; // `KTHREAD_STATE`: ready, and about to be
    let (mut off, mut n) = (0, 0);
    while let Some(p) = read_at::<Spi>(bytes, off) {
        let of = |i| read_at::<Thread>(bytes, ext_at(off, i));
        // The idle process has one for each processor, which is ready whenever that works.
        if p.pid != 0 {
            let waits = |t: &Thread| READY.contains(&t.state) && t.base_priority >= 7;
            n += (0..p.threads).map_while(of).filter(waits).count() as u32;
        }
        if p.next == 0 {
            break;
        }
        off += p.next as usize;
    }
    n
}

/// Reads the process list in `bytes` into `out`, reusing its entries and their strings.
/// On `Err`, `out` is left in an unspecified state.
fn parse(bytes: &[u8], out: &mut Vec<ProcRaw>) -> Result<()> {
    let base = bytes.as_ptr() as usize;
    let mut off = 0;
    let mut n = 0;
    for _ in 0..MAX_ENTRIES {
        let p: Spi = read_at(bytes, off).ok_or_else(|| bad("process record leaves the buffer"))?; // lang: no
        let next = p.next as usize;
        let end = if next == 0 { bytes.len() } else { off + next };
        if (next != 0 && next < size_of::<Spi>()) || end > bytes.len() {
            return Err(bad("bad next offset")); // lang: no
        }
        // Process ID 0 is the idle process.
        if p.pid != 0 {
            let pid = u32::try_from(p.pid).map_err(|_| bad("process ID too large"))?; // lang: no
            let key = ProcKey {
                pid,
                start: p.create_time,
            };

            // The kernel gives the name as an address, not an offset. It must point into the buffer.
            let len = p.image_name.Length as usize;
            let ptr = p.image_name.Buffer.0 as usize;
            let name_at = ptr.wrapping_sub(base);
            let name: &[u16] = if len == 0 {
                &[]
            } else {
                let fits = ptr >= base
                    && ptr.is_multiple_of(2)
                    && len.is_multiple_of(2)
                    && name_at.checked_add(len).is_some_and(|e| e <= bytes.len());
                if !fits {
                    return Err(bad("image name outside the buffer")); // lang: no
                }
                // SAFETY: the range lies inside `bytes` and the address is aligned for u16.
                unsafe { std::slice::from_raw_parts(ptr as *const u16, len / 2) }
            };

            // Before Windows 10 1709 the name follows the threads directly and there are no disk
            // counters: that is unknown, not an error.
            let ext = ext_at(off, p.threads);
            let ext_end = ext + size_of::<DiskCounters>();
            let name_in_ext = len != 0 && (ext..ext_end).contains(&name_at);
            let disk = read_at::<DiskCounters>(&bytes[..end], ext).filter(|_| !name_in_ext);

            if n == out.len() {
                out.push(ProcRaw {
                    key: ProcKey { pid: 0, start: 0 },
                    parent: 0,
                    image: String::new(),
                    cpu_100ns: 0,
                    mem_kb: 0,
                    read: None,
                    write: None,
                    threads: 0,
                    handles: 0,
                    base_priority: 0,
                });
            }
            let slot = &mut out[n];
            // The same key is the same process, so its name is already there.
            if slot.key != key {
                slot.image.clear();
                slot.image.extend(
                    char::decode_utf16(name.iter().copied())
                        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
                );
                slot.key = key;
            }
            slot.parent = u32::try_from(p.parent).unwrap_or(0);
            slot.cpu_100ns = p.user_time.max(0) as u64 + p.kernel_time.max(0) as u64;
            slot.mem_kb = p.ws_private / 1024;
            slot.read = disk.map(|d| d.bytes_read);
            slot.write = disk.map(|d| d.bytes_written);
            slot.threads = p.threads;
            slot.handles = p.handles;
            slot.base_priority = p.base_priority;
            n += 1;
        }
        if next == 0 {
            if n < 3 {
                return Err(bad("fewer than 3 processes")); // lang: no
            }
            out.truncate(n);
            return Ok(());
        }
        off = end;
    }
    Err(bad("too many process records")) // lang: no
}

windows::core::link!("ntdll.dll" "system" fn NtQueryInformationProcess(process: HANDLE,
    class: u32, info: *mut core::ffi::c_void, len: u32, need: *mut u32) -> NTSTATUS);

/// `ProcessCommandLineInformation`, since Windows 8.1.
const COMMAND_LINE: u32 = 60;
/// Longer command lines are cut: nobody reads more, and Windows allows 32,767.
pub const COMMAND_LINE_MAX: usize = 8192;

/// The command line of `process`, for which `PROCESS_QUERY_LIMITED_INFORMATION` is enough. The
/// kernel copies it, so 32-bit programs work the same. Cut to `COMMAND_LINE_MAX` UTF-16 units,
/// with "..." after the cut.
pub fn command_line(process: HANDLE) -> Result<String> {
    // Room for the header and the longest `UNICODE_STRING` there is; u64 for its alignment.
    let mut buf = vec![0u64; (size_of::<UNICODE_STRING>() + usize::from(u16::MAX) + 1) / 8];
    let cap = buf.len() * 8;
    // SAFETY: the pointer and length describe `buf`.
    unsafe {
        NtQueryInformationProcess(
            process,
            COMMAND_LINE,
            buf.as_mut_ptr().cast(),
            cap as u32,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    // SAFETY: `buf` is initialised, and u8 has no alignment.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), cap) };
    let s: UNICODE_STRING = read_at(bytes, 0).ok_or_else(|| bad("no command line"))?; // lang: no
    let len = usize::from(s.Length) / 2;
    if len == 0 {
        return Ok(String::new());
    }
    // The text follows the header, in the same buffer.
    let at = (s.Buffer.0 as usize).wrapping_sub(bytes.as_ptr() as usize);
    let text = at
        .checked_add(len * 2)
        .and_then(|end| bytes.get(at..end))
        .ok_or_else(|| bad("command line outside the buffer"))?; // lang: no
    let units = text
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]));
    let mut out: String = char::decode_utf16(units.take(COMMAND_LINE_MAX))
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if len > COMMAND_LINE_MAX {
        out.push_str("...");
    }
    Ok(out)
}

/// `ProcessImageInformation`.
const IMAGE: u32 = 37;

/// Whether the program of `process` was made to show windows, and not for a console. The limited
/// right is enough, and no file is read. False if Windows does not say.
pub fn is_gui(process: HANDLE) -> bool {
    // `SECTION_IMAGE_INFORMATION`: 64 bytes, with the subsystem at 32.
    let mut info = [0u64; 8];
    // SAFETY: the pointer and length describe `info`.
    let done = unsafe {
        NtQueryInformationProcess(
            process,
            IMAGE,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    done.is_ok() && info[4] as u32 == 2 // IMAGE_SUBSYSTEM_WINDOWS_GUI
}

/// Reusable snapshot buffer.
#[derive(Default)]
pub struct Snapshot {
    /// u64 so that records are aligned.
    buf: Vec<u64>,
    /// Bytes of `buf` that `procs` is from.
    len: usize,
    procs: Vec<ProcRaw>,
    /// The snapshot before `procs`, kept for its allocations.
    spare: Vec<ProcRaw>,
    time: i64,
}

impl Snapshot {
    /// Reads every process. On `Err` the previous snapshot is kept.
    pub fn take(&mut self) -> Result<&[ProcRaw]> {
        // Read before the query, with the coarse clock that process start times use, so that
        // `start >= time()` is true for exactly the processes a snapshot can have missed.
        let t = unsafe { GetSystemTimeAsFileTime() };
        let time = ((t.dwHighDateTime as i64) << 32) | t.dwLowDateTime as i64;
        let len = self.query()?;
        self.load(time, len)?;
        Ok(&self.procs)
    }

    /// What the last `take` that succeeded returned.
    pub fn procs(&self) -> &[ProcRaw] {
        &self.procs
    }

    /// How many threads waited for a processor when `take` last read.
    pub fn ready(&self) -> u32 {
        // SAFETY: `len` bytes of `buf` are initialised, and u8 has no alignment.
        ready(unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast(), self.len) })
    }

    /// When the snapshot that `take` last returned was read: 100 ns units, UTC. It does not move
    /// when `take` fails, so the difference between two values is the time the counters cover.
    /// 0 before the first snapshot, which is therefore only a baseline.
    pub fn time(&self) -> i64 {
        self.time
    }

    /// Fills `buf` and returns the number of bytes written.
    fn query(&mut self) -> Result<usize> {
        // The list can grow between two calls, so more than one retry is possible.
        for _ in 0..8 {
            let cap = self.buf.len() * 8;
            let mut need = 0u32;
            // SAFETY: the pointer and length describe `buf`.
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    self.buf.as_mut_ptr().cast(),
                    cap as u32,
                    &mut need,
                )
            };
            if status != STATUS_INFO_LENGTH_MISMATCH {
                status.ok()?;
                return Ok(need as usize);
            }
            let need = need as usize;
            let want = if need > cap { need + need / 4 } else { cap * 2 }.max(1 << 16);
            if want > MAX_BUF_BYTES {
                break;
            }
            self.buf.clear();
            self.buf.resize(want.div_ceil(8), 0);
        }
        Err(Error::from_hresult(
            STATUS_INFO_LENGTH_MISMATCH.to_hresult(),
        ))
    }

    /// Parses the first `len` bytes of `buf`. On success they become the current snapshot.
    fn load(&mut self, time: i64, len: usize) -> Result<()> {
        if len > self.buf.len() * 8 {
            return Err(bad("length larger than the buffer")); // lang: no
        }
        // SAFETY: `len` bytes of `buf` are initialised, and u8 has no alignment.
        let bytes = unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), len) };
        parse(bytes, &mut self.spare)?;
        std::mem::swap(&mut self.procs, &mut self.spare);
        (self.time, self.len) = (time, len);
        Ok(())
    }

    /// The ID of every thread, and the place of its process in what the last `take` returned. Only
    /// after one that succeeded: the next one uses the same buffer.
    pub fn threads(&self) -> impl Iterator<Item = (u32, usize)> + '_ {
        // SAFETY: `load` has checked `len`, and u8 has no alignment.
        let bytes = unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), self.len) };
        let mut next = Some(0);
        // `parse` has been through these records, so each one begins after the one before.
        let records = std::iter::from_fn(move || {
            let off = next?;
            let p: Spi = read_at(bytes, off)?;
            next = (p.next != 0).then(|| off + p.next as usize);
            Some((off, next.unwrap_or(bytes.len()), p))
        });
        let known = records.filter(|r| r.2.pid != 0).enumerate();
        known.flat_map(move |(i, (off, end, p))| {
            let first = off + size_of::<Spi>() + offset_of!(Thread, client_id) + size_of::<usize>();
            let id =
                move |k: usize| read_at::<usize>(&bytes[..end], first + k * size_of::<Thread>());
            (0..p.threads as usize).map_while(move |k| Some((id(k)? as u32, i)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    /// Eight threads for one processor: seven of them wait at any time.
    #[test]
    fn threads_that_wait_for_a_processor_are_counted() {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        let until = Instant::now() + std::time::Duration::from_millis(400);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    // GitHub starts everything below normal, and such threads do not count.
                    // SAFETY: plain calls on the current thread.
                    unsafe {
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST).unwrap();
                        assert_ne!(SetThreadAffinityMask(GetCurrentThread(), 1), 0);
                    }
                    while Instant::now() < until {}
                })
            })
            .collect();
        let mut snap = Snapshot::default();
        // Of our own threads that do not wait for something: base priority, priority and state.
        let busy = |snap: &Snapshot| {
            // SAFETY: as in `ready`.
            let bytes = unsafe { std::slice::from_raw_parts(snap.buf.as_ptr().cast(), snap.len) };
            let (mut off, mut out) = (0, Vec::new());
            while let Some(p) = read_at::<Spi>(bytes, off) {
                if p.pid == std::process::id() as usize {
                    let all =
                        (0..p.threads).map_while(|i| read_at::<Thread>(bytes, ext_at(off, i)));
                    let all = all.filter(|t| t.state != 5);
                    out.extend(all.map(|t| (t.base_priority, t.priority, t.state)));
                }
                if p.next == 0 {
                    break;
                }
                off += p.next as usize;
            }
            out
        };
        let (mut seen, mut states) = (Vec::new(), Vec::new());
        while Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
            snap.take().unwrap();
            seen.push(snap.ready());
            states = busy(&snap);
        }
        threads.into_iter().for_each(|t| t.join().unwrap());
        println!("{seen:?}, last {states:?}");
        seen.sort_unstable();
        assert!(seen[seen.len() / 2] >= 6, "{seen:?}, last {states:?}");
    }

    /// Size of the whole extension on Windows 11.
    const EXT: usize = 368;

    /// One record to put in a test buffer.
    struct Rec {
        pid: usize,
        start: i64,
        threads: u32,
        name: &'static str,
    }

    fn rec(pid: usize, start: i64, name: &'static str) -> Rec {
        Rec {
            pid,
            start,
            threads: 2,
            name,
        }
    }

    /// Writes the records as the kernel lays them out, with `ext` bytes between threads and name,
    /// and returns the byte length. Disk counters are 1000 and 2000 times the process ID.
    fn fill(buf: &mut [u64], recs: &[Rec], ext: usize) -> usize {
        let base = buf.as_mut_ptr() as *mut u8;
        let mut off = 0;
        for (i, r) in recs.iter().enumerate() {
            let name: Vec<u16> = r.name.encode_utf16().collect();
            let ext_at = ext_at(off, r.threads);
            let name_at = ext_at + ext;
            let end = (name_at + name.len() * 2).div_ceil(8) * 8;
            assert!(end <= buf.len() * 8);
            let mut p: Spi = unsafe { std::mem::zeroed() };
            p.next = if i + 1 == recs.len() {
                0
            } else {
                (end - off) as u32
            };
            p.threads = r.threads;
            p.ws_private = r.pid as u64 * 4096;
            p.create_time = r.start;
            p.user_time = 30;
            p.kernel_time = r.pid as i64;
            p.image_name.Length = (name.len() * 2) as u16;
            if !name.is_empty() {
                p.image_name.Buffer = PWSTR(unsafe { base.add(name_at) }.cast());
            }
            p.pid = r.pid;
            p.parent = r.pid / 2;
            p.handles = 7;
            p.base_priority = 8;
            p.read_bytes = 111;
            p.write_bytes = 222;
            unsafe {
                base.add(off).cast::<Spi>().write_unaligned(p);
                if ext != 0 {
                    let pid = r.pid as u64;
                    let d = DiskCounters {
                        bytes_read: pid * 1000,
                        bytes_written: pid * 2000,
                        read_ops: 1,
                        write_ops: 1,
                        flush_ops: 1,
                    };
                    base.add(ext_at).cast::<DiskCounters>().write_unaligned(d);
                }
                std::ptr::copy_nonoverlapping(
                    name.as_ptr().cast::<u8>(),
                    base.add(name_at),
                    name.len() * 2,
                );
            }
            off = end;
        }
        off
    }

    fn four() -> Vec<Rec> {
        vec![
            rec(0, 0, ""),
            rec(4, 10, "System"),
            rec(100, 20, "a.exe"),
            rec(200, 30, "b\u{e9}.exe"),
        ]
    }

    fn bytes(buf: &[u64], len: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), len) }
    }

    fn put<T>(buf: &mut [u64], off: usize, v: T) {
        assert!(off + size_of::<T>() <= buf.len() * 8);
        unsafe {
            (buf.as_mut_ptr() as *mut u8)
                .add(off)
                .cast::<T>()
                .write_unaligned(v)
        }
    }

    #[test]
    fn layouts_match_the_headers() {
        assert_eq!(size_of::<Spi>(), 256);
        assert_eq!(offset_of!(Spi, threads), 4);
        assert_eq!(offset_of!(Spi, ws_private), 8);
        assert_eq!(offset_of!(Spi, create_time), 32);
        assert_eq!(offset_of!(Spi, user_time), 40);
        assert_eq!(offset_of!(Spi, kernel_time), 48);
        assert_eq!(offset_of!(Spi, image_name), 56);
        assert_eq!(offset_of!(Spi, base_priority), 72);
        assert_eq!(offset_of!(Spi, pid), 80);
        assert_eq!(offset_of!(Spi, handles), 96);
        assert_eq!(offset_of!(Spi, read_bytes), 232);
        assert_eq!(size_of::<Thread>(), 80);
        assert_eq!(size_of::<DiskCounters>(), 40);
        assert_eq!(offset_of!(DiskCounters, bytes_written), 8);
    }

    #[test]
    fn parses_processes_and_their_disk_counters() {
        let mut recs = four();
        recs[2].threads = 0;
        recs[3].threads = 9;
        let mut buf = vec![0u64; 1024];
        let len = fill(&mut buf, &recs, EXT);
        let mut out = Vec::new();
        parse(bytes(&buf, len), &mut out).unwrap();
        assert_eq!(out.len(), 3, "the idle process is skipped");
        assert_eq!(
            out[1].key,
            ProcKey {
                pid: 100,
                start: 20
            }
        );
        assert_eq!((out[1].handles, out[1].base_priority), (7, 8));
        assert_eq!(out[1].image, "a.exe");
        assert_eq!((out[1].parent, out[2].parent), (50, 100));
        assert_eq!(out[2].image, "b\u{e9}.exe");
        assert_eq!(out[1].cpu_100ns, 130);
        assert_eq!(out[1].mem_kb, 400);
        assert_eq!((out[1].threads, out[1].handles), (0, 7));
        // From after the threads, not the all-I/O counters 111 and 222.
        assert_eq!((out[0].read, out[0].write), (Some(4000), Some(8000)));
        assert_eq!((out[1].read, out[1].write), (Some(100_000), Some(200_000)));
        assert_eq!((out[2].read, out[2].write), (Some(200_000), Some(400_000)));
    }

    #[test]
    fn records_without_disk_counters_give_unknown_not_zero() {
        // Name right after the threads, a gap too small for the counters, and no name at all.
        for (ext, name) in [(0, "a.exe"), (16, "a.exe"), (0, ""), (16, "")] {
            let recs = [rec(4, 10, name), rec(100, 20, name), rec(200, 30, name)];
            let mut buf = vec![0u64; 512];
            let len = fill(&mut buf, &recs, ext);
            let mut out = Vec::new();
            parse(bytes(&buf, len), &mut out).unwrap();
            assert_eq!(out.len(), 3);
            assert!(
                out.iter()
                    .all(|p| p.read.is_none() && p.write.is_none() && p.image == name),
                "{ext} {name}"
            );
        }
    }

    #[test]
    fn wrong_layouts_are_errors() {
        let mut out = Vec::new();
        let mut buf = vec![0u64; 512];
        let len = fill(&mut buf, &four(), EXT);
        let first = u32::from_le_bytes(bytes(&buf, 4).try_into().unwrap()) as usize;
        assert!(parse(bytes(&buf, len), &mut out).is_ok());

        // Cut inside a record header, and inside a name.
        assert!(parse(bytes(&buf, first + 100), &mut out).is_err());
        assert!(parse(bytes(&buf, len - 8), &mut out).is_err());
        assert!(parse(&[], &mut out).is_err());

        // A next offset that leaves the buffer, and ones that would not move forward.
        for next in [len as u32 + 8, u32::MAX, 8, 255] {
            let l = fill(&mut buf, &four(), EXT);
            put(&mut buf, 0, next);
            assert!(parse(bytes(&buf, l), &mut out).is_err(), "next {next}");
        }

        // A thread count that puts the counters far outside: unknown for that process only.
        let l = fill(&mut buf, &four(), EXT);
        put(&mut buf, first + offset_of!(Spi, threads), u32::MAX);
        parse(bytes(&buf, l), &mut out).unwrap();
        assert_eq!((out[0].read, out[1].read), (None, Some(100_000)));

        // A name that points outside the buffer, runs past its end, or sits at an odd address.
        let name_ptr = first + offset_of!(Spi, image_name) + 8;
        let start = buf.as_ptr() as usize;
        for at in [start - 2, start + len - 2, start + len, start + 257, 8] {
            let l = fill(&mut buf, &four(), EXT);
            put(&mut buf, name_ptr, at);
            assert!(parse(bytes(&buf, l), &mut out).is_err(), "name at {at:#x}");
        }

        // A process ID above 32 bits.
        let l = fill(&mut buf, &four(), EXT);
        put(&mut buf, first + offset_of!(Spi, pid), 1usize << 40);
        assert!(parse(bytes(&buf, l), &mut out).is_err());

        // Fewer than 3 processes.
        let l = fill(&mut buf, &four()[..3], EXT);
        assert!(parse(bytes(&buf, l), &mut out).is_err());
    }

    #[test]
    fn an_endless_list_is_an_error() {
        let n = MAX_ENTRIES + 1;
        let mut buf = vec![0u64; n * 32];
        for i in 0..n {
            put(&mut buf, i * 256, 256u32);
            put(&mut buf, i * 256 + offset_of!(Spi, pid), i + 1);
        }
        let mut out = Vec::new();
        assert!(parse(bytes(&buf, n * 256), &mut out).is_err());
        put(&mut buf, (MAX_ENTRIES - 1) * 256, 0u32);
        parse(bytes(&buf, MAX_ENTRIES * 256), &mut out).unwrap();
        assert_eq!(out.len(), MAX_ENTRIES);
    }

    #[test]
    fn a_failed_snapshot_keeps_the_previous_one_and_its_time() {
        const SEC: i64 = 10_000_000;
        let mut s = Snapshot {
            buf: vec![0u64; 512],
            ..Default::default()
        };
        let len = fill(&mut s.buf, &four(), EXT);
        s.load(5 * SEC, len).unwrap();
        let before = s.procs.clone();
        let name = s.procs[0].image.as_ptr();

        // One second later the read fails.
        put(&mut s.buf, 0, 8u32);
        assert!(s.load(6 * SEC, len).is_err());
        assert!(s.load(6 * SEC, usize::MAX).is_err());
        assert_eq!(s.procs, before);
        assert_eq!(s.time(), 5 * SEC);

        // The next good one is two seconds after the last good one, not one.
        let prev = s.time();
        let len = fill(&mut s.buf, &four(), EXT);
        s.load(7 * SEC, len).unwrap();
        assert_eq!(s.time() - prev, 2 * SEC);
        assert_eq!(s.procs, before);

        // Entries and their strings are reused, not allocated again.
        let len = fill(&mut s.buf, &four(), EXT);
        s.load(8 * SEC, len).unwrap();
        assert_eq!(s.procs[0].image.as_ptr(), name);
    }

    #[test]
    fn a_changed_process_in_a_reused_entry_gets_its_own_name() {
        let mut s = Snapshot {
            buf: vec![0u64; 512],
            ..Default::default()
        };
        for _ in 0..2 {
            let len = fill(&mut s.buf, &four(), EXT);
            s.load(1, len).unwrap();
        }
        // a.exe exits, and its ID is reused by a process with a longer name.
        let mut recs = four();
        recs[2] = rec(100, 21, "longer-name.exe");
        let len = fill(&mut s.buf, &recs, EXT);
        s.load(2, len).unwrap();
        assert_eq!(
            s.procs[1].key,
            ProcKey {
                pid: 100,
                start: 21
            }
        );
        assert_eq!(s.procs[1].image, "longer-name.exe");
        // A failed read in between must not leave a stale name behind.
        let len = fill(&mut s.buf, &recs[..3], EXT);
        assert!(s.load(3, len).is_err());
        let len = fill(
            &mut s.buf,
            &[
                rec(4, 10, "System"),
                rec(200, 31, "b.exe"),
                rec(300, 40, "c.exe"),
            ],
            EXT,
        );
        s.load(4, len).unwrap();
        let names: Vec<&str> = s.procs.iter().map(|p| p.image.as_str()).collect();
        assert_eq!(names, ["System", "b.exe", "c.exe"]);
    }

    fn own_start() -> i64 {
        let mut t = [FILETIME::default(); 4];
        let [c, e, k, u] = &mut t;
        unsafe { GetProcessTimes(GetCurrentProcess(), c, e, k, u) }.unwrap();
        ((t[0].dwHighDateTime as i64) << 32) | t[0].dwLowDateTime as i64
    }

    #[test]
    fn live_snapshot_has_this_process_with_its_exact_start_time() {
        let mut s = Snapshot::default();
        let me = ProcKey {
            pid: std::process::id(),
            start: own_start(),
        };
        let first = s
            .take()
            .unwrap()
            .iter()
            .find(|p| p.key == me)
            .expect("this process")
            .clone();
        assert!(
            first.image.to_ascii_lowercase().ends_with(".exe"),
            "{}",
            first.image
        );
        assert!(first.threads >= 1 && first.handles >= 1 && first.mem_kb > 0);
        let t0 = s.time();
        assert!(t0 >= me.start);

        let procs = s.take().unwrap();
        assert!(procs.len() >= 3);
        assert!(procs.iter().all(|p| p.key.pid != 0));
        assert!(
            procs.iter().all(|p| p.read.is_some() && p.write.is_some()),
            "disk counters for every process"
        );
        let again = procs.iter().find(|p| p.key == me).unwrap();
        assert!(again.cpu_100ns >= first.cpu_100ns);
        assert!(again.read >= first.read && again.write >= first.write);
        assert!(s.time() >= t0);
    }

    /// The offset of the disk counters is not documented, so check it against the running kernel:
    /// with the right thread size, the space between threads and name is the same for every process.
    #[test]
    fn live_records_have_the_same_space_after_their_threads() {
        let mut s = Snapshot::default();
        let len = s.query().unwrap();
        let b = bytes(&s.buf, len);
        let mut gaps = std::collections::HashSet::new();
        let mut off = 0;
        loop {
            let p: Spi = read_at(b, off).unwrap();
            if p.image_name.Length != 0 {
                let name_at = p.image_name.Buffer.0 as usize - b.as_ptr() as usize;
                gaps.insert(name_at as i64 - ext_at(off, p.threads) as i64);
            }
            if p.next == 0 {
                break;
            }
            off += p.next as usize;
        }
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!(
            gaps.iter().all(|&g| g >= size_of::<DiskCounters>() as i64),
            "{gaps:?}"
        );
    }

    /// A 64-bit and a 32-bit child, asked through handles with only the limited right.
    #[test]
    fn command_line_of_children_through_a_limited_handle() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let windows = std::env::var("SystemRoot").unwrap();
        let long = "x".repeat(COMMAND_LINE_MAX);
        for (dir, last) in [
            ("System32", "two words"),
            ("SysWOW64", "two words"),
            ("System32", long.as_str()),
        ] {
            // `/k` waits for more input, so the child lives until it is killed.
            let mut child = Command::new(format!(r"{windows}\{dir}\cmd.exe"))
                .args(["/d", "/k", "rem", last])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap();
            // SAFETY: the handle only has the right to ask, and is closed by `Owned`.
            let line = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, child.id()) }
                .map(|h| unsafe { windows::core::Owned::new(h) })
                .and_then(|h| {
                    assert!(!is_gui(*h));
                    command_line(*h)
                });
            let _ = child.kill();
            let _ = child.wait();
            let line = line.unwrap();
            assert!(line.contains(dir), "{line}");
            if last.len() < COMMAND_LINE_MAX {
                assert!(line.ends_with(r#"/d /k rem "two words""#), "{line}");
            } else {
                assert!(line.ends_with("xxx..."), "cut");
                assert_eq!(line.len(), COMMAND_LINE_MAX + 3);
            }
        }
    }

    #[test]
    fn explorer_shows_windows() {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let mut s = Snapshot::default();
        let all = s.take().unwrap();
        // There is none where nobody is signed in.
        for p in all.iter().filter(|p| p.image == "explorer.exe") {
            // SAFETY: the handle only has the right to ask, and is closed by `Owned`.
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.key.pid) };
            let gui = h.map(|h| is_gui(*unsafe { windows::core::Owned::new(h) }));
            assert!(gui.unwrap_or(true));
        }
    }

    #[test]
    #[ignore = "speed"]
    fn speed_60_snapshots() {
        let mut s = Snapshot::default();
        s.take().unwrap();
        s.take().unwrap();
        let (buf, cap) = (s.buf.as_ptr(), s.procs.capacity() + s.spare.capacity());
        let mut ms = Vec::new();
        let mut count = 0;
        for _ in 0..60 {
            let t = Instant::now();
            count = s.take().unwrap().len();
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        ms.sort_by(|a, b| a.total_cmp(b));
        println!(
            "snapshot: {count} processes, median {:.2} ms, max {:.2} ms, buffer {} KB",
            ms[30],
            ms[59],
            s.buf.len() * 8 / 1024
        );
        assert!(ms[30] < 10.0);
        assert_eq!(s.buf.as_ptr(), buf, "the buffer is reused");
        assert_eq!(
            s.procs.capacity() + s.spare.capacity(),
            cap,
            "the lists are reused"
        );
    }

    #[test]
    #[ignore = "writes 64 MiB to the temp folder"]
    fn disk_counters_leave_out_network_bytes() {
        use std::io::{Read, Write};
        use std::os::windows::fs::OpenOptionsExt;
        const MIB: u64 = 1 << 20;
        let me = std::process::id();
        let mut s = Snapshot::default();
        let written = |s: &mut Snapshot| {
            s.take()
                .unwrap()
                .iter()
                .find(|p| p.key.pid == me)
                .unwrap()
                .write
                .unwrap()
        };
        let before = written(&mut s);
        let chunk = vec![0x5au8; MIB as usize];

        let path = std::env::temp_dir().join(format!("taskcontrol-nt-test-{me}.bin"));
        // FILE_FLAG_WRITE_THROUGH, so the writes reach the disk from this process.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(0x8000_0000)
            .open(&path)
            .unwrap();
        for _ in 0..64 {
            f.write_all(&chunk).unwrap();
        }
        f.sync_all().unwrap();
        drop(f);
        std::fs::remove_file(&path).unwrap();
        let file = written(&mut s) - before;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let reader = std::thread::spawn(move || {
            let mut got = 0u64;
            let mut buf = vec![0u8; 1 << 16];
            let (mut c, _) = listener.accept().unwrap();
            while let Ok(n @ 1..) = c.read(&mut buf) {
                got += n as u64;
            }
            got
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        for _ in 0..64 {
            c.write_all(&chunk).unwrap();
        }
        drop(c);
        assert_eq!(reader.join().unwrap(), 64 * MIB);

        let grew = written(&mut s) - before;
        println!(
            "disk bytes written: {:.2} MiB after the file, {:.2} MiB after the network",
            file as f64 / MIB as f64,
            grew as f64 / MIB as f64
        );
        assert!((64 * MIB..=80 * MIB).contains(&grew), "{grew}");
    }

    #[test]
    fn threads_have_their_process() {
        let mut snap = Snapshot {
            buf: vec![0; 1024],
            ..Snapshot::default()
        };
        let mut recs = four();
        recs[2].threads = 0;
        recs[3].threads = 3;
        let len = fill(&mut snap.buf, &recs, EXT);
        let mut off = 0;
        for (r, n) in recs.iter().zip([10, 20, 30, 40]) {
            for k in 0..r.threads as usize {
                let at = off + size_of::<Spi>() + k * size_of::<Thread>();
                let id = at + offset_of!(Thread, client_id);
                put(&mut snap.buf, id, [r.pid, n + k]);
            }
            let next: u32 = read_at(bytes(&snap.buf, len), off).unwrap();
            off += next as usize;
        }
        snap.load(1, len).unwrap();
        // The idle process has none that count, and the next one is the first of the list.
        let got: Vec<_> = snap.threads().collect();
        assert_eq!(got, [(20, 0), (21, 0), (40, 2), (41, 2), (42, 2)]);

        // A count of threads that the record has no room for ends where the record does.
        put(&mut snap.buf, 4, 1_000_000u32);
        assert!(snap.threads().count() < 100);
        assert_eq!(Snapshot::default().threads().count(), 0);
    }

    #[test]
    fn the_threads_of_this_process_are_real() {
        let mut snap = Snapshot::default();
        snap.take().unwrap();
        let me = std::process::id();
        let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let at = snap.procs().iter().position(|p| p.key.pid == me).unwrap();
        assert!(snap.threads().any(|t| t == (thread, at)));
        let all: u32 = snap.procs().iter().map(|p| p.threads).sum();
        assert_eq!(snap.threads().count(), all as usize);
    }
}
