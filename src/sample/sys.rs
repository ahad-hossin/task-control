//! CPU, memory and network totals. T5.

use std::collections::HashMap;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessorPerformanceInformation, SYSTEM_INFORMATION_CLASS,
};
use windows::Win32::Foundation::{FILETIME, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIfTable2, MIB_IF_ROW2,
};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{
    GetPhysicallyInstalledSystemMemory, GetTickCount64,
};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION;

use crate::sample::delta::delta;

/// One reading. `None` is unknown.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct SysRaw {
    /// 0.01% of the whole machine since the previous read.
    pub cpu: Option<u64>,
    pub mem_kb: Option<u64>,
    pub mem_total_kb: Option<u64>,
    pub commit_kb: Option<u64>,
    /// Bytes since the previous read.
    pub net_rx: Option<u64>,
    pub net_tx: Option<u64>,
    pub uptime_s: Option<u64>,
    pub mem_reserved_kb: Option<u64>,
    pub mem_cached_kb: Option<u64>,
}

/// `SYSTEM_MEMORY_LIST_INFORMATION`, class 80. Counts are pages.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // some fields only fix the layout
struct MemoryList {
    zero: usize,
    free: usize,
    modified: usize,
    modified_no_write: usize,
    bad: usize,
    standby: [usize; 8],
    repurposed: [usize; 8],
    modified_page_file: usize,
}

const CLASS_MEMORY_LIST: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(80);
const RETRY: Duration = Duration::from_secs(60);
/// A per-core baseline older than this is from an earlier opening of the view.
const CORES_STALE: Duration = Duration::from_secs(3);

/// Switches a source off after 3 failures in a row and lets one attempt through every 60 s.
#[derive(Default)]
struct Gate {
    fails: u8,
    retry_at: Option<Instant>,
}

impl Gate {
    fn open(&self) -> bool {
        self.retry_at.is_none_or(|at| Instant::now() >= at)
    }

    fn note(&mut self, ok: bool) {
        if ok {
            *self = Self::default();
        } else {
            self.fails = (self.fails + 1).min(3);
            if self.fails == 3 {
                self.retry_at = Some(Instant::now() + RETRY);
            }
        }
    }
}

/// Busy share in 0.01%. Kernel time includes idle time. `None` if no time passed.
fn cpu_busy(d_idle: u64, d_kernel: u64, d_user: u64) -> Option<u64> {
    let total = d_kernel as u128 + d_user as u128;
    (total > 0).then(|| (total.saturating_sub(d_idle as u128) * 10_000 / total) as u64)
}

fn busy_between(prev: [u64; 3], now: [u64; 3]) -> Option<u64> {
    cpu_busy(
        now[0].checked_sub(prev[0])?,
        now[1].checked_sub(prev[1])?,
        now[2].checked_sub(prev[2])?,
    )
}

/// Bytes received and sent since the last call, over `rows` of (interface, received, sent).
/// An interface that appears is a baseline. One that is missing is forgotten.
fn net_delta(
    state: &mut HashMap<u64, (u64, u64, u32)>,
    tick: u32,
    rows: impl Iterator<Item = (u64, u64, u64)>,
) -> (u64, u64) {
    let (mut rx, mut tx) = (0u64, 0u64);
    for (luid, r, t) in rows {
        let old = state.insert(luid, (r, t, tick));
        rx += delta(old.map(|o| o.0), r, false);
        tx += delta(old.map(|o| o.1), t, false);
    }
    state.retain(|_, v| v.2 == tick);
    (rx, tx)
}

#[derive(Default)]
pub struct SysProbe {
    /// Idle, kernel and user time at the previous read.
    cpu: Option<[u64; 3]>,
    installed_kb: Option<u64>,
    /// Interface LUID to received bytes, sent bytes and the tick it was last seen.
    net: HashMap<u64, (u64, u64, u32)>,
    net_tick: u32,
    net_has_baseline: bool,
    /// LUIDs of the real adapters, and when they were listed.
    interfaces: Vec<u64>,
    listed_at: Option<Instant>,
    net_gate: Gate,
    cached_gate: Gate,
    cores: Vec<[u64; 3]>,
    cores_at: Option<Instant>,
    cores_gate: Gate,
}

impl SysProbe {
    pub fn new() -> Self {
        let mut kb = 0u64;
        let installed_kb = unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }
            .is_ok()
            .then_some(kb);
        Self {
            installed_kb,
            ..Default::default()
        }
    }

    pub fn read(&mut self) -> SysRaw {
        let mut raw = SysRaw {
            uptime_s: Some(unsafe { GetTickCount64() } / 1000),
            ..Default::default()
        };

        let mut t = [FILETIME::default(); 3];
        let [idle, kernel, user] = &mut t;
        if unsafe { GetSystemTimes(Some(idle), Some(kernel), Some(user)) }.is_ok() {
            let now = t.map(|f| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64);
            // After a failed read the next value covers the whole time since the last good one.
            raw.cpu = self
                .cpu
                .replace(now)
                .and_then(|prev| busy_between(prev, now));
        }

        let mut pi = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        if unsafe { GetPerformanceInfo(&mut pi, pi.cb) }.is_ok() {
            let kb = |pages: usize| pages as u64 * pi.PageSize as u64 / 1024;
            let total = kb(pi.PhysicalTotal);
            raw.mem_total_kb = Some(total);
            raw.mem_kb = Some(kb(pi.PhysicalTotal.saturating_sub(pi.PhysicalAvailable)));
            raw.commit_kb = Some(kb(pi.CommitTotal));
            raw.mem_reserved_kb = self.installed_kb.map(|i| i.saturating_sub(total));
            raw.mem_cached_kb = self.cached_pages().map(kb);
        }

        if let Some((rx, tx)) = self.net() {
            raw.net_rx = Some(rx);
            raw.net_tx = Some(tx);
        }
        raw
    }

    /// Standby plus modified pages, as Task Manager's "Cached".
    fn cached_pages(&mut self) -> Option<usize> {
        if !self.cached_gate.open() {
            return None;
        }
        let mut list = MemoryList::default();
        let size = size_of::<MemoryList>() as u32;
        let mut len = 0u32;
        // SAFETY: the pointer and length describe `list`.
        let status = unsafe {
            NtQuerySystemInformation(CLASS_MEMORY_LIST, (&raw mut list).cast(), size, &mut len)
        };
        let ok = status.is_ok() && len == size;
        self.cached_gate.note(ok);
        ok.then(|| list.standby.iter().sum::<usize>() + list.modified)
    }

    /// Lists the real adapters. Bit 0 of the flags is HardwareInterface: without it the same
    /// traffic would be counted once per filter layer.
    fn list_interfaces(&mut self) -> bool {
        let mut table = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) } != NO_ERROR || table.is_null() {
            return false;
        }
        // SAFETY: on success the table holds `NumEntries` rows, and it is freed below.
        let rows = unsafe {
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        self.interfaces.clear();
        let real = rows
            .iter()
            .filter(|r| r.InterfaceAndOperStatusFlags._bitfield & 1 != 0);
        self.interfaces
            .extend(real.map(|r| unsafe { r.InterfaceLuid.Value }));
        unsafe { FreeMibTable(table.cast()) };
        true
    }

    fn net(&mut self) -> Option<(u64, u64)> {
        // The whole table costs about 2.5 ms, one adapter 20 us, so the list is only renewed
        // once a minute. A new adapter is therefore seen up to a minute late.
        if self.listed_at.is_none_or(|at| at.elapsed() >= RETRY) && self.net_gate.open() {
            let ok = self.list_interfaces();
            self.net_gate.note(ok);
            if ok {
                self.listed_at = Some(Instant::now());
            }
        }
        self.listed_at?;
        self.net_tick = self.net_tick.wrapping_add(1);
        // An adapter that is down keeps its counters, so it is read too: it adds 0 and needs no
        // new baseline when it comes back. One that was removed fails and is forgotten.
        let rows = self.interfaces.iter().filter_map(|&luid| {
            let mut row = MIB_IF_ROW2 {
                InterfaceLuid: NET_LUID_LH { Value: luid },
                ..Default::default()
            };
            (unsafe { GetIfEntry2(&mut row) } == NO_ERROR).then_some((
                luid,
                row.InOctets,
                row.OutOctets,
            ))
        });
        let sum = net_delta(&mut self.net, self.net_tick, rows);
        std::mem::replace(&mut self.net_has_baseline, true).then_some(sum)
    }

    /// Use per logical processor, 0.01%. Called only while the per-core view is open.
    pub fn read_cores(&mut self) -> Option<Vec<u16>> {
        if !self.cores_gate.open() {
            return None;
        }
        // shortcut: only the processor group of this thread (at most 64 logical processors);
        // use SystemProcessorPerformanceInformationEx per group for larger machines.
        let mut buf = [SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); 64];
        let one = size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>();
        let mut len = 0u32;
        // SAFETY: the pointer and length describe `buf`.
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessorPerformanceInformation,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut len,
            )
        };
        let len = len as usize;
        let ok = status.is_ok() && len != 0 && len.is_multiple_of(one) && len <= size_of_val(&buf);
        self.cores_gate.note(ok);
        if !ok {
            self.cores.clear();
            return None;
        }
        let now = buf[..len / one]
            .iter()
            .map(|c| [c.IdleTime as u64, c.KernelTime as u64, c.UserTime as u64]);
        let fresh = self
            .cores_at
            .replace(Instant::now())
            .is_some_and(|at| at.elapsed() < CORES_STALE)
            && self.cores.len() == now.len();
        let out = fresh.then(|| {
            now.clone()
                .zip(&self.cores)
                .map(|(n, &p)| busy_between(p, n).unwrap_or(0) as u16)
                .collect()
        });
        self.cores.clear();
        self.cores.extend(now);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::disk::Disks;
    use std::mem::offset_of;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    #[test]
    fn layouts_match_the_headers() {
        assert_eq!(size_of::<MemoryList>(), 176);
        assert_eq!(offset_of!(MemoryList, modified), 16);
        assert_eq!(offset_of!(MemoryList, standby), 40);
        assert_eq!(offset_of!(MemoryList, modified_page_file), 168);
        assert_eq!(size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>(), 48);
        assert_eq!(CLASS_MEMORY_LIST.0, 80);
    }

    #[test]
    fn cpu_busy_rules() {
        assert_eq!(cpu_busy(50, 100, 0), Some(5000));
        assert_eq!(cpu_busy(0, 0, 0), None);
        assert_eq!(cpu_busy(0, 60, 40), Some(10_000));
        assert_eq!(cpu_busy(100, 60, 40), Some(0));
        assert_eq!(
            cpu_busy(150, 60, 40),
            Some(0),
            "idle above the total is 0, not negative"
        );
        assert_eq!(cpu_busy(u64::MAX / 2, u64::MAX, u64::MAX), Some(7500));
        // A counter that went backwards gives no value.
        assert_eq!(busy_between([10, 100, 100], [60, 200, 100]), Some(5000));
        assert_eq!(busy_between([10, 100, 100], [5, 200, 100]), None);
        assert_eq!(busy_between([10, 100, 100], [10, 100, 100]), None);
    }

    #[test]
    fn network_delta_per_interface() {
        let mut state = HashMap::new();
        // First sight is a baseline.
        assert_eq!(
            net_delta(&mut state, 1, [(7, 1000, 500)].into_iter()),
            (0, 0)
        );
        assert_eq!(
            net_delta(&mut state, 2, [(7, 1300, 510)].into_iter()),
            (300, 10)
        );
        // A second interface appears: its total so far is not this second's traffic.
        assert_eq!(
            net_delta(
                &mut state,
                3,
                [(7, 1400, 510), (9, 1 << 40, 1 << 30)].into_iter()
            ),
            (100, 0)
        );
        assert_eq!(
            net_delta(
                &mut state,
                4,
                [(7, 1400, 520), (9, (1 << 40) + 5, 1 << 30)].into_iter()
            ),
            (5, 10)
        );
        // A counter that went backwards (adapter reset) is a new baseline.
        assert_eq!(
            net_delta(
                &mut state,
                5,
                [(7, 20, 30), (9, (1 << 40) + 5, 1 << 30)].into_iter()
            ),
            (0, 0)
        );
        assert_eq!(
            net_delta(
                &mut state,
                6,
                [(7, 25, 30), (9, (1 << 40) + 5, 1 << 30)].into_iter()
            ),
            (5, 0)
        );
        // An interface that goes away is forgotten, so it is a baseline when it comes back.
        assert_eq!(
            net_delta(&mut state, 7, [(9, (1 << 40) + 6, 1 << 30)].into_iter()),
            (1, 0)
        );
        assert_eq!(state.len(), 1);
        assert_eq!(
            net_delta(
                &mut state,
                8,
                [(7, 9000, 9000), (9, (1 << 40) + 6, 1 << 30)].into_iter()
            ),
            (0, 0)
        );
        assert_eq!(net_delta(&mut state, 9, std::iter::empty()), (0, 0));
        assert!(state.is_empty());
    }

    #[test]
    fn gate_closes_after_three_failures_in_a_row() {
        let mut g = Gate::default();
        assert!(g.open());
        g.note(false);
        g.note(false);
        g.note(true);
        g.note(false);
        g.note(false);
        assert!(g.open(), "two in a row are not enough");
        g.note(false);
        assert!(!g.open());
        assert!(g.retry_at.unwrap() > Instant::now() + RETRY - Duration::from_secs(1));
        // The one attempt after the wait fails: closed for another 60 s.
        g.retry_at = Some(Instant::now());
        assert!(g.open());
        g.note(false);
        assert!(!g.open());
        g.note(true);
        assert!(g.open() && g.fails == 0);
    }

    #[test]
    fn live_two_reads() {
        let mut p = SysProbe::new();
        let first = p.read();
        assert_eq!(
            (first.cpu, first.net_rx, first.net_tx),
            (None, None, None),
            "the first read is a baseline"
        );
        assert_eq!(p.read_cores(), None);
        std::thread::sleep(Duration::from_millis(200));
        let r = p.read();
        println!("{r:?}");
        assert!(r.cpu.unwrap() <= 10_000);
        let (used, total) = (r.mem_kb.unwrap(), r.mem_total_kb.unwrap());
        assert!(used > 0 && used < total);
        assert!(r.commit_kb.unwrap() > 0);
        assert!(r.uptime_s.is_some());
        assert!(r.net_rx.is_some() && r.net_tx.is_some());
        assert!(r.mem_cached_kb.is_none_or(|c| c < total));
        let cores = p.read_cores().expect("per-core use");
        println!("{cores:?}");
        assert!(!cores.is_empty() && cores.iter().all(|&c| c <= 10_000));
    }

    #[test]
    fn stale_core_baseline_is_not_used() {
        let mut p = SysProbe::new();
        assert_eq!(p.read_cores(), None);
        p.cores_at = Some(Instant::now() - CORES_STALE);
        assert_eq!(p.read_cores(), None, "the view was closed in between");
        assert!(p.read_cores().is_some());
    }

    fn handles() -> i64 {
        let mut n = 0u32;
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
        n as i64
    }

    #[test]
    fn live_1000_reads_leak_no_handles() {
        let mut p = SysProbe::new();
        let mut d = Disks::default();
        d.refresh();
        p.read();
        d.read();
        // Other tests open and close handles at the same time, so a round can be off. A leak
        // of one handle per read is off by 1000 in every round.
        let mut seen = Vec::new();
        for _ in 0..5 {
            let before = handles();
            let t = Instant::now();
            for i in 0..1000 {
                p.read();
                p.read_cores();
                d.read();
                if i % 100 == 0 {
                    d.refresh();
                }
            }
            let grew = handles() - before;
            println!(
                "1000 reads: {:.0} us each, handles {grew:+}",
                t.elapsed().as_secs_f64() * 1e3
            );
            if grew.abs() <= 2 {
                return;
            }
            seen.push(grew);
        }
        panic!("handle count changed in every round: {seen:?}");
    }
}
