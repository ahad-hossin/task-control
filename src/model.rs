//! Plain shared types. No Windows imports. Plan section 2; T1 owns this file and its tests.

/// Process identity. `start` is CreateTime in 100 ns units, UTC.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ProcKey {
    pub pid: u32,
    pub start: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Measure {
    Cpu,
    Mem,
    Disk,
    Gpu,
    Net,
    Procs,
    Temp,
    Power,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    S1,
    M1,
    M5,
}

impl Level {
    /// Seconds per row.
    pub const fn secs(self) -> i64 {
        match self {
            Level::S1 => 1,
            Level::M1 => 60,
            Level::M5 => 300,
        }
    }

    /// SQL table name.
    pub const fn table(self) -> &'static str {
        match self {
            Level::S1 => "s1",
            Level::M1 => "m1",
            Level::M5 => "m5",
        }
    }
}

/// Number of fields an entry can hold.
pub const NF: usize = 16;

/// One app or device in a packed list. Bit `i` of `mask` set means `v[i]` is present.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Entry {
    pub id: u32,
    pub mask: u32,
    pub v: [u64; NF],
}

// App fields (bit numbers).
pub const A_CPU: usize = 0;
pub const A_MEM: usize = 1;
pub const A_DISK_R: usize = 2;
pub const A_DISK_W: usize = 3;
pub const A_GPU: usize = 4;
pub const A_VRAM: usize = 5;
pub const A_NET_RX: usize = 6;
pub const A_NET_TX: usize = 7;
pub const A_PROCS: usize = 8;
pub const A_CPU_PK: usize = 9;
pub const A_MEM_PK: usize = 10;
pub const A_GPU_PK: usize = 11;
pub const A_VRAM_PK: usize = 12;
pub const A_DISK_PK: usize = 13;
pub const A_NET_PK: usize = 14;
/// 0.1 J in this step, from CPU and GPU above idle.
pub const A_ENERGY: usize = 15;

// Device fields.
pub const D_DISK_R: usize = 0;
pub const D_DISK_W: usize = 1;
pub const D_DISK_ACT: usize = 2;
pub const D_DISK_ACT_PK: usize = 3;
pub const D_GPU: usize = 4;
pub const D_GPU_PK: usize = 5;
pub const D_VRAM: usize = 6;
pub const D_VRAM_PK: usize = 7;
pub const D_VRAM_TOTAL: usize = 8;
pub const D_DISK_PK: usize = 9;
/// 0.1 °C, of a disk or a GPU. Left out when it is not known.
pub const D_TEMP: usize = 10;
pub const D_TEMP_PK: usize = 11;

/// Number of system columns.
pub const NS: usize = 30;

/// SQL column names of the system values, in `SysVals::v` order.
pub const SYS_COLS: [&str; NS] = [
    "cpu",
    "cpu_pk",
    "mem",
    "mem_pk",
    "mem_total",
    "commit_kb",
    "disk_r",
    "disk_w",
    "disk_pk",
    "disk_act",
    "disk_act_pk",
    "gpu",
    "gpu_pk",
    "vram",
    "vram_pk",
    "vram_total",
    "net_rx",
    "net_tx",
    "net_pk",
    "procs",
    "procs_pk",
    "threads",
    "handles",
    "cpu_temp",
    "cpu_temp_pk",
    "e_cpu",
    "e_gpu",
    "e_est",
    "e_loss",
    "power_pk",
];

// Indexes into `SYS_COLS` and `SysVals::v`.
pub const S_CPU: usize = 0;
pub const S_CPU_PK: usize = 1;
pub const S_MEM: usize = 2;
pub const S_MEM_PK: usize = 3;
pub const S_MEM_TOTAL: usize = 4;
pub const S_COMMIT_KB: usize = 5;
pub const S_DISK_R: usize = 6;
pub const S_DISK_W: usize = 7;
pub const S_DISK_PK: usize = 8;
pub const S_DISK_ACT: usize = 9;
pub const S_DISK_ACT_PK: usize = 10;
pub const S_GPU: usize = 11;
pub const S_GPU_PK: usize = 12;
pub const S_VRAM: usize = 13;
pub const S_VRAM_PK: usize = 14;
pub const S_VRAM_TOTAL: usize = 15;
pub const S_NET_RX: usize = 16;
pub const S_NET_TX: usize = 17;
pub const S_NET_PK: usize = 18;
pub const S_PROCS: usize = 19;
pub const S_PROCS_PK: usize = 20;
pub const S_THREADS: usize = 21;
pub const S_HANDLES: usize = 22;
/// 0.1 °C.
pub const S_CPU_TEMP: usize = 23;
pub const S_CPU_TEMP_PK: usize = 24;
/// Energy in 0.1 J: CPU, GPU, the estimated parts (memory, disks, motherboard and fans), and the
/// loss of the power supply.
pub const S_E_CPU: usize = 25;
pub const S_E_GPU: usize = 26;
pub const S_E_EST: usize = 27;
pub const S_E_LOSS: usize = 28;
/// The most the four took together in one second, 0.1 W.
pub const S_POWER_PK: usize = 29;

/// How a system column is rolled up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Weighted average; holds the index of its peak column, if it has one.
    Avg(Option<usize>),
    Peak,
    Sum,
    Max,
}

pub const SYS_KIND: [Kind; NS] = [
    Kind::Avg(Some(S_CPU_PK)),      // cpu
    Kind::Peak,                     // cpu_pk
    Kind::Avg(Some(S_MEM_PK)),      // mem
    Kind::Peak,                     // mem_pk
    Kind::Max,                      // mem_total
    Kind::Avg(None),                // commit_kb
    Kind::Sum,                      // disk_r
    Kind::Sum,                      // disk_w
    Kind::Peak,                     // disk_pk
    Kind::Avg(Some(S_DISK_ACT_PK)), // disk_act
    Kind::Peak,                     // disk_act_pk
    Kind::Avg(Some(S_GPU_PK)),      // gpu
    Kind::Peak,                     // gpu_pk
    Kind::Avg(Some(S_VRAM_PK)),     // vram
    Kind::Peak,                     // vram_pk
    Kind::Max,                      // vram_total
    Kind::Sum,                      // net_rx
    Kind::Sum,                      // net_tx
    Kind::Peak,                     // net_pk
    Kind::Avg(Some(S_PROCS_PK)),    // procs
    Kind::Peak,                     // procs_pk
    Kind::Avg(None),                // threads
    Kind::Avg(None),                // handles
    Kind::Avg(Some(S_CPU_TEMP_PK)), // cpu_temp
    Kind::Peak,                     // cpu_temp_pk
    Kind::Sum,                      // e_cpu
    Kind::Sum,                      // e_gpu
    Kind::Sum,                      // e_est
    Kind::Sum,                      // e_loss
    Kind::Peak,                     // power_pk
];

/// System values of one row. `n` is the seconds of recording covered. `None` is unknown, never zero.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct SysVals {
    pub n: u32,
    pub v: [Option<u64>; NS],
}

/// One stored row. `dev` and `apps` are packed lists (see `pack`).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Row {
    pub t: i64,
    pub sys: SysVals,
    pub dev: Vec<u8>,
    pub apps: Vec<u8>,
}
