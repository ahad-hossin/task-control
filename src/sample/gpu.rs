//! Adapter and per-process GPU and VRAM. T6.
//!
//! All figures come from the graphics kernel (`D3DKMTQueryStatistics`), the source Task Manager uses.
//! A node is one engine of an adapter (3D, copy, video decode, ...). A segment is one memory pool;
//! `Aperture == 0` marks dedicated memory, anything else is shared system memory.

use std::ptr::addr_of_mut;
use std::time::Instant;

use windows::core::PWSTR;
use windows::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
    D3DKMTQueryStatistics, D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERREGISTRYINFO, D3DKMT_ADAPTERTYPE,
    D3DKMT_ADAPTER_PERFDATA, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2, D3DKMT_OPENADAPTERFROMLUID,
    D3DKMT_PNP_KEY_HARDWARE, D3DKMT_QUERYADAPTERINFO, D3DKMT_QUERYSTATISTICS,
    D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE,
    D3DKMT_QUERYSTATISTICS_PROCESS_ADAPTER, D3DKMT_QUERYSTATISTICS_PROCESS_NODE,
    D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT, D3DKMT_QUERYSTATISTICS_RESULT,
    D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE, D3DKMT_QUERY_DEVICE_IDS,
    D3DKMT_QUERY_PHYSICAL_ADAPTER_PNP_KEY, D3DKMT_UMD_DRIVER_VERSION, KMTQAITYPE_ADAPTERPERFDATA,
    KMTQAITYPE_ADAPTERREGISTRYINFO, KMTQAITYPE_ADAPTERTYPE, KMTQAITYPE_PHYSICALADAPTERDEVICEIDS,
    KMTQAITYPE_PHYSICALADAPTERPNPKEY, KMTQAITYPE_UMD_DRIVER_VERSION, KMTQUERYADAPTERINFOTYPE,
};
use windows::Win32::Foundation::{HANDLE, LUID};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GpuRaw {
    /// Stable key: the device's PnP instance path, upper case. The same after a restart, a reboot
    /// or a driver reset, unlike the adapter LUID.
    pub key: String,
    pub name: String,
    /// Driver version as Windows shows it, like `32.0.16.2140`.
    pub driver: String,
    /// Busiest node, 0.01%, since the previous read. `None` on the first read and when a counter went backwards.
    pub gpu: Option<u64>,
    /// Dedicated memory in use.
    pub vram_kb: Option<u64>,
    pub vram_total_kb: Option<u64>,
}

/// The most adapters one enumeration returns (`MAX_ENUM_ADAPTERS` in d3dkmthk.h).
const MAX_ADAPTERS: usize = 16;
/// An adapter is switched off after this many failed reads in a row, until the next `refresh`.
const MAX_FAILS: u32 = 3;

// Bits of `D3DKMT_ADAPTERTYPE`.
const TYPE_RENDER: u32 = 1 << 0;
const TYPE_SOFTWARE: u32 = 1 << 2;
const TYPE_INDIRECT_DISPLAY: u32 = 1 << 6;

struct Adapter {
    luid: LUID,
    key: String,
    name: String,
    driver: String,
    nodes: u32,
    /// Segments holding dedicated memory.
    segments: Vec<u32>,
    /// Time and per-node running time of the previous read.
    prev: Option<(Instant, Vec<i64>)>,
    fails: u32,
}

#[derive(Default)]
pub struct Gpus {
    adapters: Vec<Adapter>,
    /// Goes up whenever the set of readable adapters changes.
    generation: u64,
}

/// What one process used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProcGpuUse {
    /// Busiest node over all adapters, 0.01%, since the previous read with the same `ProcGpu`: the
    /// same meaning as `GpuRaw::gpu`. `None` on the first read, on the first read after the adapter
    /// list changed, and when a counter went backwards.
    pub gpu: Option<u64>,
    /// Dedicated memory in bytes.
    pub vram: u64,
}

/// Running time per node on each adapter a process holds a context on.
type NodeTimes = Vec<(LUID, Vec<i64>)>;

/// The previous read of one process. Keep one beside each process handle and drop it with the handle.
/// It holds no heap memory for a process that has no GPU running time.
#[derive(Default)]
pub struct ProcGpu {
    /// Time of the previous read, and the adapter generation it saw.
    then: Option<(Instant, u64)>,
    times: NodeTimes,
}

impl ProcGpu {
    /// Stores `cur` and returns the use since the previous read.
    fn update(&mut self, now: Instant, generation: u64, cur: NodeTimes) -> Option<u64> {
        let gpu = match self.then {
            Some((then, seen)) if seen == generation => {
                process_use(&self.times, &cur, elapsed_100ns(then, now))
            }
            // Adapters were added, removed or given new LUIDs: nothing to compare with.
            _ => None,
        };
        self.then = Some((now, generation));
        self.times = cur;
        gpu
    }
}

impl Gpus {
    /// Lists adapters. Called at start, on display change and every 60 s.
    /// Keeps the counters of adapters that are still there, and switches failed ones back on.
    pub fn refresh(&mut self) {
        let mut infos = [D3DKMT_ADAPTERINFO::default(); MAX_ADAPTERS];
        let mut list = D3DKMT_ENUMADAPTERS2 {
            NumAdapters: MAX_ADAPTERS as u32,
            pAdapters: infos.as_mut_ptr(),
        };
        // SAFETY: `list` points at `MAX_ADAPTERS` writable entries.
        if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_err() {
            return; // Keep the old list; its reads fail on their own if the adapters are gone.
        }
        let mut found: Vec<Adapter> = Vec::new();
        for info in &infos[..(list.NumAdapters as usize).min(MAX_ADAPTERS)] {
            // SAFETY: the handle is open until the close below.
            if let Some(adapter) = unsafe { describe(info) } {
                // A virtual display can present the GPU it renders on under a second LUID.
                if !found.iter().any(|f| f.key == adapter.key) {
                    found.push(adapter);
                }
            }
            // Every handle the enumeration returned is ours to close, kept or not.
            // SAFETY: plain call with a handle we own.
            let _ = unsafe {
                D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                    hAdapter: info.hAdapter,
                })
            };
        }
        for adapter in &mut found {
            if let Some(old) = self.adapters.iter_mut().find(|o| o.luid == adapter.luid) {
                adapter.prev = old.prev.take();
            }
        }
        let readable = |list: &[Adapter]| -> Vec<LUID> {
            let on = list.iter().filter(|a| a.fails < MAX_FAILS);
            on.map(|a| a.luid).collect()
        };
        if readable(&self.adapters) != readable(&found) {
            self.generation += 1;
        }
        self.adapters = found;
    }

    pub fn read_total(&mut self) -> Vec<GpuRaw> {
        let now = Instant::now();
        self.adapters
            .iter_mut()
            .map(|a| {
                let (gpu, vram) = if a.fails < MAX_FAILS {
                    a.read(now)
                } else {
                    (None, None)
                };
                GpuRaw {
                    key: a.key.clone(),
                    name: a.name.clone(),
                    driver: a.driver.clone(),
                    gpu,
                    vram_kb: vram
                        .and_then(|(used, total)| vram_ok(used, total).then_some(used / 1024)),
                    vram_total_kb: vram.map(|(_, total)| total / 1024),
                }
            })
            .collect()
    }

    /// Key, temperature in 0.1 °C and share of the power limit in 0.1 % of each adapter, where its
    /// driver reports them. An adapter is opened for the read only, so none is held open while its
    /// driver is replaced.
    pub fn perf(&mut self) -> Vec<(String, Option<u32>, Option<u32>)> {
        let all = self.adapters.iter();
        all.map(|a| {
            let p = perf_data(a.luid);
            // The kernel fills in 0 for what the driver leaves out.
            let some =
                |f: fn(&D3DKMT_ADAPTER_PERFDATA) -> u32| p.as_ref().map(f).filter(|&v| v > 0);
            (a.key.clone(), some(|p| p.Temperature), some(|p| p.Power))
        })
        .collect()
    }

    /// GPU use and dedicated VRAM of one process. `state` belongs to that process alone.
    ///
    /// `None` means unknown: no adapter is readable. The state is then cleared, so the next read
    /// is a first read.
    /// The memory is what the process itself committed (the Windows counter "GPU Process Memory\Local Usage"),
    /// so the figures of all processes add up to no more than the adapter's. Task Manager's per-process
    /// column also counts memory shared between processes and can be higher.
    /// The handle needs `PROCESS_QUERY_INFORMATION`. With only the limited right the kernel answers
    /// exactly as for a process that never touched the GPU, so such a process reads as zero use.
    #[cfg(test)]
    pub fn read_process(&self, process: HANDLE, state: &mut ProcGpu) -> Option<ProcGpuUse> {
        self.read_process_by(process, state, |_, _| {})
    }

    /// The same. With more than one adapter, `each` gets the use of every one the process has used,
    /// with its place in the list of `read_total`.
    pub fn read_process_by(
        &self,
        process: HANDLE,
        state: &mut ProcGpu,
        mut each: impl FnMut(usize, u64),
    ) -> Option<ProcGpuUse> {
        let Some((times, vram)) = self.process(process, true) else {
            *state = ProcGpu::default();
            return None;
        };
        let now = Instant::now();
        if let (true, Some((then, seen))) = (self.adapters.len() > 1, state.then) {
            for one in times.iter().filter(|_| seen == self.generation) {
                let elapsed = elapsed_100ns(then, now);
                let part = process_use(&state.times, std::slice::from_ref(one), elapsed);
                let at = self.adapters.iter().position(|a| a.luid == one.0);
                if let (Some(part @ 1..), Some(at)) = (part, at) {
                    each(at, part);
                }
            }
        }
        let gpu = state.update(now, self.generation, times);
        Some(ProcGpuUse { gpu, vram })
    }

    /// Node times and dedicated bytes of one process.
    /// `gate` asks first whether the process uses the adapter at all, which saves every other call for most processes.
    fn process(&self, process: HANDLE, gate: bool) -> Option<(NodeTimes, u64)> {
        let (mut all, mut bytes, mut readable) = (NodeTimes::new(), 0u64, false);
        for a in self.adapters.iter().filter(|a| a.fails < MAX_FAILS) {
            readable = true;
            // SAFETY: `query` only needs a handle value; a bad one makes the call fail.
            unsafe {
                let used =
                    query(D3DKMT_QUERYSTATISTICS_PROCESS_ADAPTER, a.luid, process, 0).is_some();
                if !used && gate {
                    continue;
                }
                // A failing node or segment read means the process has nothing there: some
                // processes open the adapter and never render.
                let times: Vec<i64> = (0..a.nodes)
                    .map(|node| {
                        query(D3DKMT_QUERYSTATISTICS_PROCESS_NODE, a.luid, process, node)
                            .map_or(0, |r| r.ProcessNodeInformation.RunningTime)
                    })
                    .collect();
                for &segment in &a.segments {
                    let kind = D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT;
                    bytes += query(kind, a.luid, process, segment)
                        .map_or(0, |r| r.ProcessSegmentInformation.BytesCommitted);
                }
                if times.iter().any(|&t| t != 0) {
                    all.push((a.luid, times));
                }
            }
        }
        readable.then_some((all, bytes))
    }
}

impl Adapter {
    /// Use in 0.01%, and dedicated memory (used, total) in bytes.
    fn read(&mut self, now: Instant) -> (Option<u64>, Option<(u64, u64)>) {
        let none = HANDLE::default();
        let mut cur = Vec::with_capacity(self.nodes as usize);
        let (mut used, mut total) = (0u64, 0u64);
        // SAFETY: plain calls; every result is checked.
        let ok = unsafe {
            (0..self.nodes).all(|node| {
                query(D3DKMT_QUERYSTATISTICS_NODE, self.luid, none, node)
                    .map(|r| cur.push(r.NodeInformation.GlobalInformation.RunningTime))
                    .is_some()
            }) && self.segments.iter().all(|&segment| {
                query(D3DKMT_QUERYSTATISTICS_SEGMENT, self.luid, none, segment)
                    .map(|r| {
                        used += r.SegmentInformation.BytesResident;
                        total += r.SegmentInformation.CommitLimit;
                    })
                    .is_some()
            })
        };
        if !ok {
            self.fails += 1;
            self.prev = None;
            return (None, None);
        }
        self.fails = 0;
        let gpu = self
            .prev
            .as_ref()
            .and_then(|(then, prev)| adapter_use(prev, &cur, elapsed_100ns(*then, now)));
        self.prev = Some((now, cur));
        (gpu, (!self.segments.is_empty()).then_some((used, total)))
    }
}

/// Use of one node in 0.01%. `None` when the counter went backwards (driver reset): the real use is not known.
fn node_use(prev: i64, cur: i64, elapsed_100ns: u64) -> Option<u64> {
    if cur < prev || elapsed_100ns == 0 {
        return None;
    }
    let part = (cur - prev) as u128 * 10000 / elapsed_100ns as u128;
    Some(part.min(10000) as u64)
}

/// The busiest node. `None` if any node is unknown, because a reset touches them all.
fn adapter_use(prev: &[i64], cur: &[i64], elapsed_100ns: u64) -> Option<u64> {
    if prev.len() != cur.len() {
        return None;
    }
    let mut busiest = None;
    for (&p, &c) in prev.iter().zip(cur) {
        busiest = busiest.max(Some(node_use(p, c, elapsed_100ns)?));
    }
    busiest
}

/// The busiest node of one process over all adapters, 0.01%.
fn process_use(
    prev: &[(LUID, Vec<i64>)],
    cur: &[(LUID, Vec<i64>)],
    elapsed_100ns: u64,
) -> Option<u64> {
    let mut busiest = 0;
    for (luid, times) in cur {
        let before = prev.iter().find(|p| p.0 == *luid).map(|p| p.1.as_slice());
        for (node, &time) in times.iter().enumerate() {
            // No earlier entry: the process had no context on this adapter, so it started at zero.
            let was = before.map_or(Some(0), |b| b.get(node).copied())?;
            busiest = busiest.max(node_use(was, time, elapsed_100ns)?);
        }
    }
    Some(busiest)
}

fn elapsed_100ns(then: Instant, now: Instant) -> u64 {
    (now.duration_since(then).as_nanos() / 100) as u64
}

/// False when the used figure cannot be real.
fn vram_ok(used: u64, total: u64) -> bool {
    used <= total.saturating_mul(2)
}

/// True for a real GPU: it renders, and is neither the software renderer nor a virtual display.
fn is_physical(type_bits: u32) -> bool {
    type_bits & TYPE_RENDER != 0 && type_bits & (TYPE_SOFTWARE | TYPE_INDIRECT_DISPLAY) == 0
}

/// The PnP instance path inside a registry path such as
/// `\REGISTRY\MACHINE\SYSTEM\ControlSet001\Enum\PCI\VEN_10DE&DEV_2C02\5C88\Device Parameters`.
fn key_from_registry(path: &str) -> Option<String> {
    let upper = path.to_uppercase();
    let rest = &upper[upper.find("\\ENUM\\")? + 6..];
    let key = rest.strip_suffix("\\DEVICE PARAMETERS").unwrap_or(rest);
    (!key.is_empty()).then(|| key.to_string())
}

fn version_text(v: u64) -> String {
    format!(
        "{}.{}.{}.{}",
        v >> 48,
        (v >> 32) & 0xffff,
        (v >> 16) & 0xffff,
        v & 0xffff
    )
}

fn text(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

/// One statistics read. `id` is the node or segment number.
///
/// # Safety
/// Always sound to call; it is unsafe only because it wraps a raw system call.
unsafe fn query(
    kind: D3DKMT_QUERYSTATISTICS_TYPE,
    luid: LUID,
    process: HANDLE,
    id: u32,
) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut q = D3DKMT_QUERYSTATISTICS {
        Type: kind,
        AdapterLuid: luid,
        hProcess: process,
        ..Default::default()
    };
    // Node and segment numbers share the first four bytes of this union.
    q.Anonymous.QueryNode.NodeId = id;
    // The call is declared with a const pointer but writes the result, so hand it a mutable one.
    let p = addr_of_mut!(q);
    if D3DKMTQueryStatistics(p).is_err() {
        return None;
    }
    Some(std::ptr::read_volatile(addr_of_mut!((*p).QueryResult)))
}

/// Fills `data` with one adapter property.
///
/// # Safety
/// `T` must be the structure the kernel defines for `kind`.
unsafe fn adapter_info<T>(adapter: u32, kind: KMTQUERYADAPTERINFOTYPE, data: &mut T) -> bool {
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: adapter,
        Type: kind,
        pPrivateDriverData: (data as *mut T).cast(),
        PrivateDriverDataSize: size_of::<T>() as u32,
    };
    D3DKMTQueryAdapterInfo(&mut q).is_ok()
}

fn perf_data(luid: LUID) -> Option<D3DKMT_ADAPTER_PERFDATA> {
    let mut open = D3DKMT_OPENADAPTERFROMLUID {
        AdapterLuid: luid,
        ..Default::default()
    };
    let mut data = D3DKMT_ADAPTER_PERFDATA::default();
    // SAFETY: the handle is open until the close, and the type fits the property.
    unsafe {
        D3DKMTOpenAdapterFromLuid(&mut open).ok().ok()?;
        let ok = adapter_info(open.hAdapter, KMTQAITYPE_ADAPTERPERFDATA, &mut data);
        let _ = D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        });
        ok.then_some(data)
    }
}

/// Reads what stays fixed about an adapter. `None` for adapters that are not a real GPU or cannot be read.
///
/// # Safety
/// `info.hAdapter` must be an open adapter handle.
unsafe fn describe(info: &D3DKMT_ADAPTERINFO) -> Option<Adapter> {
    let (handle, luid, none) = (info.hAdapter, info.AdapterLuid, HANDLE::default());
    let mut kind = D3DKMT_ADAPTERTYPE::default();
    if !adapter_info(handle, KMTQAITYPE_ADAPTERTYPE, &mut kind)
        || !is_physical(kind.Anonymous.Value)
    {
        return None;
    }
    let stats = query(D3DKMT_QUERYSTATISTICS_ADAPTER, luid, none, 0)?.AdapterInformation;
    let segments = (0..stats.NbSegments)
        .filter(|&s| {
            query(D3DKMT_QUERYSTATISTICS_SEGMENT, luid, none, s)
                .is_some_and(|r| r.SegmentInformation.Aperture == 0)
        })
        .collect();
    let mut registry = D3DKMT_ADAPTERREGISTRYINFO::default();
    let _ = adapter_info(handle, KMTQAITYPE_ADAPTERREGISTRYINFO, &mut registry);
    let mut version = D3DKMT_UMD_DRIVER_VERSION::default();
    let driver = if adapter_info(handle, KMTQAITYPE_UMD_DRIVER_VERSION, &mut version) {
        version_text(version.DriverVersion as u64)
    } else {
        String::new()
    };
    Some(Adapter {
        luid,
        key: device_key(handle)?,
        name: text(&registry.AdapterString),
        driver,
        nodes: stats.NodeCount,
        segments,
        prev: None,
        fails: 0,
    })
}

/// # Safety
/// `adapter` must be an open adapter handle.
unsafe fn device_key(adapter: u32) -> Option<String> {
    let mut path = [0u16; 512];
    let mut len = path.len() as u32;
    let mut pnp = D3DKMT_QUERY_PHYSICAL_ADAPTER_PNP_KEY {
        PhysicalAdapterIndex: 0,
        PnPKeyType: D3DKMT_PNP_KEY_HARDWARE,
        pDest: PWSTR(path.as_mut_ptr()),
        pCchDest: &mut len,
    };
    if adapter_info(adapter, KMTQAITYPE_PHYSICALADAPTERPNPKEY, &mut pnp) {
        if let Some(key) = key_from_registry(&text(&path)) {
            return Some(key);
        }
    }
    // Hardware identifiers: stable too, but two identical cards would share them.
    let mut ids = D3DKMT_QUERY_DEVICE_IDS::default();
    if !adapter_info(adapter, KMTQAITYPE_PHYSICALADAPTERDEVICEIDS, &mut ids) {
        return None;
    }
    let d = ids.DeviceIds;
    Some(format!(
        "VEN_{:04X}&DEV_{:04X}&SUBSYS_{:04X}{:04X}&REV_{:02X}",
        d.VendorID, d.DeviceID, d.SubSystemID, d.SubVendorID, d.RevisionID
    ))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::EnumProcesses;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_QUERY_INFORMATION,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::*;

    #[test]
    fn node_use_rules() {
        assert_eq!(node_use(0, 5_000_000, 10_000_000), Some(5000));
        assert_eq!(node_use(7, 7, 10_000_000), Some(0));
        // A driver reset restarts the counter: unknown, not zero.
        assert_eq!(node_use(5_000_000, 100, 10_000_000), None);
        assert_eq!(node_use(0, 100, 0), None);
        // More running time than time passed is clamped to 100%.
        assert_eq!(node_use(0, 30_000_000, 10_000_000), Some(10000));
    }

    #[test]
    fn adapter_use_is_the_busiest_node() {
        assert_eq!(
            adapter_use(&[0, 0, 0], &[1_000_000, 4_000_000, 0], 10_000_000),
            Some(4000)
        );
        // One node went backwards: the whole adapter is unknown for this read.
        assert_eq!(adapter_use(&[0, 9], &[4_000_000, 0], 10_000_000), None);
        assert_eq!(adapter_use(&[0], &[0, 0], 10_000_000), None);
        assert_eq!(adapter_use(&[], &[], 10_000_000), None);
    }

    const A: LUID = LUID {
        LowPart: 1,
        HighPart: 0x7fff_fff0,
    };
    const B: LUID = LUID {
        LowPart: 2,
        HighPart: 0x7fff_fff0,
    };
    const SECOND: u64 = 10_000_000;

    #[test]
    fn process_use_is_the_busiest_node() {
        // Two nodes busy at once: 60% and 50% is 60%, not 110%.
        let prev = vec![(A, vec![0, 0])];
        let cur = vec![(A, vec![6_000_000, 5_000_000])];
        assert_eq!(process_use(&prev, &cur, SECOND), Some(6000));
        // Two GPUs: the busiest node of either.
        let prev = vec![(A, vec![10, 10]), (B, vec![10])];
        let cur = vec![(A, vec![1_000_010, 10]), (B, vec![7_000_010])];
        assert_eq!(process_use(&prev, &cur, SECOND), Some(7000));
        // First use of an adapter since the previous read starts from zero.
        assert_eq!(
            process_use(&vec![], &vec![(A, vec![3_000_000])], SECOND),
            Some(3000)
        );
        // The context on A is gone; B goes on.
        assert_eq!(
            process_use(&prev, &vec![(B, vec![2_000_010])], SECOND),
            Some(2000)
        );
        // No GPU use at all is a known zero.
        assert_eq!(process_use(&vec![], &vec![], SECOND), Some(0));
        // A counter went backwards, or the node count changed: unknown.
        assert_eq!(process_use(&prev, &vec![(B, vec![5])], SECOND), None);
        assert_eq!(process_use(&prev, &vec![(B, vec![10, 10])], SECOND), None);
    }

    #[test]
    fn process_state_follows_nodes_adapters_and_time() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let hour = 3600 * SECOND as i64;
        let mut state = ProcGpu::default();
        assert_eq!(
            state.update(at(0), 1, vec![(A, vec![hour, 0])]),
            None,
            "first read"
        );
        // The process moves from node 0, where it ran for an hour, to node 1.
        assert_eq!(
            state.update(at(1), 1, vec![(A, vec![hour, 5_000_000])]),
            Some(5000)
        );
        // A skipped round: time is measured per state, so 2 s here.
        assert_eq!(
            state.update(at(3), 1, vec![(A, vec![hour, 15_000_000])]),
            Some(5000)
        );
        // A second adapter appears: no comparison across the change, then normal again.
        let both = |a: i64, b: i64| vec![(A, vec![hour, a]), (B, vec![b])];
        assert_eq!(state.update(at(4), 2, both(15_000_000, hour)), None);
        assert_eq!(
            state.update(at(5), 2, both(16_000_000, hour + 2_000_000)),
            Some(2000)
        );
        // Adapter A disappears between reads.
        assert_eq!(
            state.update(at(6), 3, vec![(B, vec![hour + 2_000_000])]),
            None
        );
        assert_eq!(
            state.update(at(7), 3, vec![(B, vec![hour + 6_000_000])]),
            Some(4000)
        );
        // A driver reset gives the adapter a new LUID and restarts its counters.
        assert_eq!(state.update(at(8), 4, vec![(A, vec![1_000_000])]), None);
        assert_eq!(
            state.update(at(9), 4, vec![(A, vec![4_000_000])]),
            Some(3000)
        );
    }

    fn dead_adapter() -> Adapter {
        Adapter {
            luid: A,
            key: "TEST".into(),
            name: String::new(),
            driver: String::new(),
            nodes: 1,
            segments: vec![0],
            prev: None,
            fails: 0,
        }
    }

    #[test]
    fn perf_of_an_adapter_that_is_gone_is_unknown() {
        let mut gpus = Gpus {
            adapters: vec![dead_adapter()],
            generation: 0,
        };
        assert_eq!(gpus.perf(), [("TEST".to_string(), None, None)]);
    }

    /// With an adapter listed, a process without a context on it reads as zero and keeps an empty state.
    #[test]
    fn idle_process_state_holds_no_heap_memory() {
        let gpus = Gpus {
            adapters: vec![dead_adapter()],
            generation: 0,
        };
        let (mut state, me) = (ProcGpu::default(), unsafe { GetCurrentProcess() });
        let first = gpus.read_process(me, &mut state);
        assert_eq!(first, Some(ProcGpuUse { gpu: None, vram: 0 }));
        let second = gpus.read_process(me, &mut state);
        assert_eq!(
            second,
            Some(ProcGpuUse {
                gpu: Some(0),
                vram: 0
            })
        );
        assert_eq!(state.times.capacity(), 0);
        assert!(size_of::<ProcGpu>() <= 64);
    }

    #[test]
    fn vram_sanity() {
        assert!(vram_ok(0, 0));
        assert!(vram_ok(20, 10));
        assert!(!vram_ok(21, 10));
        assert!(vram_ok(1, u64::MAX));
    }

    /// The three type values are the ones this PC's adapters report.
    #[test]
    fn only_real_gpus_are_kept() {
        assert!(is_physical(0b10_0011_0001_1011)); // RTX 5080
        assert!(!is_physical(0b00_0011_0100_0010)); // virtual display that mirrors the RTX 5080
        assert!(!is_physical(0b00_0001_0000_0101)); // Microsoft Basic Render Driver
        assert!(!is_physical(0));
    }

    #[test]
    fn key_is_the_pnp_instance() {
        let path = r"\REGISTRY\MACHINE\SYSTEM\ControlSet001\Enum\PCI\VEN_10DE&DEV_2C02&SUBSYS_20961DD5&REV_A1\5c882123762DB04800\Device Parameters";
        let key = r"PCI\VEN_10DE&DEV_2C02&SUBSYS_20961DD5&REV_A1\5C882123762DB04800";
        assert_eq!(key_from_registry(path).as_deref(), Some(key));
        assert_eq!(
            key_from_registry(r"\Registry\Machine\System\CurrentControlSet\Enum\ROOT\X\0000")
                .as_deref(),
            Some(r"ROOT\X\0000")
        );
        assert_eq!(
            key_from_registry(r"\REGISTRY\MACHINE\SYSTEM\ControlSet001\Enum\"),
            None
        );
        assert_eq!(key_from_registry(""), None);
    }

    #[test]
    fn version_and_text() {
        assert_eq!(version_text(0x0020_0000_0010_085c), "32.0.16.2140");
        assert_eq!(text(&[b'a' as u16, b'b' as u16, 0, b'c' as u16]), "ab");
        assert_eq!(text(&[b'a' as u16]), "a");
    }

    /// The kernel checks this size; a wrong one makes every statistics call fail.
    #[test]
    fn struct_sizes() {
        assert_eq!(size_of::<D3DKMT_QUERYSTATISTICS>(), 808);
        assert_eq!(size_of::<D3DKMT_ADAPTERINFO>(), 20);
        assert_eq!(size_of::<D3DKMT_ADAPTER_PERFDATA>(), 64);
        assert_eq!(size_of::<D3DKMT_ADAPTERREGISTRYINFO>(), 2080);
        assert_eq!(size_of::<D3DKMT_QUERY_PHYSICAL_ADAPTER_PNP_KEY>(), 24);
    }

    /// Opens every enumerated adapter, closes it again and returns the largest handle slot seen.
    fn top_adapter_slot() -> u32 {
        let mut infos = [D3DKMT_ADAPTERINFO::default(); MAX_ADAPTERS];
        let mut list = D3DKMT_ENUMADAPTERS2 {
            NumAdapters: MAX_ADAPTERS as u32,
            pAdapters: infos.as_mut_ptr(),
        };
        if unsafe { D3DKMTEnumAdapters2(&mut list) }.is_err() {
            return 0;
        }
        let mut top = 0;
        for info in &infos[..list.NumAdapters as usize] {
            // The low bits of a graphics kernel handle are its slot in the handle table, times 64.
            top = top.max((info.hAdapter & 0x00ff_ffff) >> 6);
            assert!(unsafe {
                D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                    hAdapter: info.hAdapter,
                })
            }
            .is_ok());
        }
        top
    }

    fn handle_count() -> u32 {
        let mut n = 0;
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
        n
    }

    /// Runs on any machine, also one without a GPU, where the list stays empty.
    #[test]
    fn refresh_and_reads_leak_no_handles() {
        crate::recorder::in_child("sample::gpu::tests::child_leaks_no_handles");
    }

    #[test]
    #[ignore = "run in a child process by refresh_and_reads_leak_no_handles"]
    fn child_leaks_no_handles() {
        let mut gpus = Gpus::default();
        gpus.refresh();
        gpus.read_total();
        let (handles, slot) = (handle_count(), top_adapter_slot());
        let mut state = ProcGpu::default();
        for _ in 0..1000 {
            gpus.refresh();
        }
        for _ in 0..200 {
            gpus.read_total();
            gpus.perf();
            gpus.read_process(unsafe { GetCurrentProcess() }, &mut state);
        }
        // Windows starts and ends threads of its own, so allow some noise.
        let now = handle_count();
        assert!(now < handles + 100, "handles went from {handles} to {now}");
        // Adapter handles are not counted above. A leaked one keeps its slot, so 1000 leaking rounds
        // would push new handles at least 1000 slots up.
        let grown = top_adapter_slot().saturating_sub(slot);
        assert!(grown < 500, "adapter handle slots grew by {grown}");
    }

    #[test]
    fn reads_are_sane_on_any_machine() {
        let mut gpus = Gpus::default();
        assert!(gpus.read_total().is_empty());
        let (mut state, me) = (ProcGpu::default(), unsafe { GetCurrentProcess() });
        assert_eq!(gpus.read_process(me, &mut state), None);
        gpus.refresh();
        let first = gpus.read_total();
        assert!(
            first.iter().all(|g| g.gpu.is_none()),
            "first read is a baseline"
        );
        std::thread::sleep(Duration::from_millis(50));
        gpus.refresh(); // Must keep the baseline.
        let second = gpus.read_total();
        assert_eq!(first.len(), second.len());
        for g in &second {
            assert!(!g.key.is_empty());
            assert!(g.gpu.is_some_and(|v| v <= 10000), "{g:?}");
            let perf = gpus.perf();
            let p = perf.iter().find(|p| p.0 == g.key).unwrap();
            assert!(p.1.is_none_or(|t| (1..1500).contains(&t)), "{p:?}");
            assert!(p.2.is_none_or(|w| (1..3000).contains(&w)), "{p:?}");
            assert!(g
                .vram_kb
                .zip(g.vram_total_kb)
                .is_none_or(|(used, total)| used <= total * 2));
        }
        let mut keys: Vec<&str> = second.iter().map(|g| g.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), second.len(), "a device is listed once");
    }

    /// Process states compare reads only within one generation.
    #[test]
    fn refresh_marks_a_changed_adapter_set() {
        let mut gpus = Gpus {
            adapters: vec![dead_adapter()],
            generation: 0,
        };
        gpus.refresh();
        assert_eq!(gpus.generation, 1, "the test adapter went away");
        gpus.refresh();
        assert_eq!(gpus.generation, 1, "nothing changed");
    }

    /// An adapter that stops answering is switched off, and `refresh` drops it.
    #[test]
    fn failing_adapter_is_switched_off() {
        let mut gpus = Gpus {
            adapters: vec![dead_adapter()],
            generation: 0,
        };
        let (mut state, me) = (ProcGpu::default(), unsafe { GetCurrentProcess() });
        assert!(gpus.read_process(me, &mut state).is_some());
        for _ in 0..5 {
            let read = gpus.read_total();
            assert_eq!(
                (read[0].gpu, read[0].vram_kb, read[0].vram_total_kb),
                (None, None, None)
            );
        }
        assert_eq!(gpus.adapters[0].fails, MAX_FAILS);
        assert_eq!(gpus.read_process(me, &mut state), None);
        assert!(state.then.is_none(), "an unknown read clears the state");
        gpus.refresh();
        assert!(gpus.adapters.iter().all(|a| a.key != "TEST"));
    }

    /// Every process this user may open, with its ID. The bool is true for the full query right.
    fn open_all() -> Vec<(u32, HANDLE, bool)> {
        let mut pids = vec![0u32; 8192];
        let mut bytes = 0;
        unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut bytes) }.unwrap();
        pids.truncate(bytes as usize / 4);
        pids.into_iter()
            .filter_map(|pid| unsafe {
                OpenProcess(PROCESS_QUERY_INFORMATION, false, pid)
                    .map(|h| (pid, h, true))
                    .or_else(|_| {
                        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                            .map(|h| (pid, h, false))
                    })
                    .ok()
            })
            .collect()
    }

    fn close_all(processes: Vec<(u32, HANDLE, bool)>) {
        for (_, handle, _) in processes {
            unsafe { CloseHandle(handle) }.unwrap();
        }
    }

    fn median_ms(mut run: impl FnMut()) -> f64 {
        let mut ms: Vec<f64> = (0..31)
            .map(|_| {
                let start = Instant::now();
                run();
                start.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        ms[15]
    }

    /// Hardware: this PC has one real GPU, an RTX 5080, behind three enumerated adapters.
    #[test]
    #[ignore = "needs this PC's RTX 5080"]
    fn this_pc_lists_the_rtx_5080_once() {
        let mut gpus = Gpus::default();
        gpus.refresh();
        let first = gpus.read_total();
        println!("{first:#?}");
        assert_eq!(
            first.len(),
            1,
            "the virtual display and the software renderer are left out"
        );
        let gpu = &first[0];
        assert!(gpu.name.contains("RTX 5080"));
        assert!(gpu.key.starts_with(r"PCI\VEN_10DE&DEV_"));
        assert_eq!(gpu.driver.split('.').count(), 4);
        let gib = gpu.vram_total_kb.unwrap() as f64 / 1048576.0;
        assert!((15.0..17.0).contains(&gib), "{gib} GiB");
        assert!(gpu.vram_kb.unwrap() > 0);
        let perf = gpus.perf();
        println!("{perf:?}");
        assert!(perf[0].1.is_some() && perf[0].2.is_some());
        let mut again = Gpus::default();
        again.refresh();
        assert_eq!(again.read_total()[0].key, gpu.key);
    }

    /// Speed, and proof that asking "does this process use the adapter" first loses nothing.
    /// Covers the processes this user may open; from an admin prompt that is nearly all of them.
    #[test]
    #[ignore = "measures speed on a real GPU"]
    fn process_round_speed() {
        let mut gpus = Gpus::default();
        gpus.refresh();
        assert!(!gpus.adapters.is_empty());
        let processes = open_all();
        let full = processes.iter().filter(|p| p.2).count();
        let (mut calls_before, mut calls_after) = (0, 0);
        for a in &gpus.adapters {
            let rest = a.nodes + a.segments.len() as u32;
            let users = processes
                .iter()
                .filter(|p| {
                    unsafe { query(D3DKMT_QUERYSTATISTICS_PROCESS_ADAPTER, a.luid, p.1, 0) }
                        .is_some()
                })
                .count() as u32;
            println!("{}: {users} processes hold a context", a.name);
            calls_before += processes.len() as u32 * (1 + rest);
            calls_after += processes.len() as u32 + users * rest;
        }
        let sum = |r: Option<(NodeTimes, u64)>| {
            r.map(|(times, bytes)| (times.iter().flat_map(|t| &t.1).sum::<i64>(), bytes))
        };
        for &(pid, handle, _) in &processes {
            let gated = sum(gpus.process(handle, true));
            let all = sum(gpus.process(handle, false));
            // Nothing the gate skips may hold time or memory. Running time only grows, so the
            // later full read can be ahead, never behind.
            match (gated, all) {
                (Some((0, 0)), Some(all)) => assert_eq!(all, (0, 0), "pid {pid} lost by the gate"),
                (Some((t1, _)), Some((t2, _))) => assert!(t2 >= t1, "pid {pid}"),
                (None, _) | (_, None) => panic!("an adapter is readable"),
            }
        }
        let before = median_ms(|| {
            processes.iter().for_each(|p| {
                let _ = gpus.process(p.1, false);
            })
        });
        let mut states: Vec<ProcGpu> = processes.iter().map(|_| ProcGpu::default()).collect();
        let after = median_ms(|| {
            for (p, state) in processes.iter().zip(&mut states) {
                let _ = gpus.read_process(p.1, state);
            }
        });
        let heap = states.iter().filter(|s| s.times.capacity() > 0).count();
        println!("{heap} of {} states hold heap memory", states.len());
        println!(
            "{} processes opened ({full} with the full right); one round: every call {before:.3} ms \
             ({calls_before} calls), gated {after:.3} ms ({calls_after} calls)",
            processes.len(),
        );
        close_all(processes);
        assert!(after < 25.0);
    }

    /// Prints one line a second for a comparison with nvidia-smi and the Windows GPU counters.
    #[test]
    #[ignore = "prints live figures for a manual comparison"]
    fn print_live_figures() {
        let mut gpus = Gpus::default();
        gpus.refresh();
        gpus.read_total();
        let processes = open_all();
        let mut states: Vec<ProcGpu> = processes.iter().map(|_| ProcGpu::default()).collect();
        for (p, state) in processes.iter().zip(&mut states) {
            gpus.read_process(p.1, state);
        }
        for _ in 0..20 {
            std::thread::sleep(Duration::from_secs(1));
            let total = gpus.read_total();
            let clock = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            for g in &total {
                println!(
                    "t={clock} total gpu={:?} vram_kb={:?} vram_total_kb={:?}",
                    g.gpu, g.vram_kb, g.vram_total_kb
                );
            }
            for (&(pid, handle, _), state) in processes.iter().zip(&mut states) {
                if let Some(u) = gpus.read_process(handle, state) {
                    if u.vram > 0 || u.gpu != Some(0) {
                        println!(
                            "t={clock} pid={pid} gpu={:?} vram_kb={}",
                            u.gpu,
                            u.vram / 1024
                        );
                    }
                }
            }
        }
        close_all(processes);
    }
}
