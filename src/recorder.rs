//! Joins sampler output into rows, the live ring, and the writer thread. T9.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use crate::apps::Registry;
use crate::model::{Entry, Level, Measure, ProcKey, Row, SysVals};
use crate::sample::SamplerCmd;
use crate::ui::graph::Pt;

// `kind` values of `DeviceInfo` and of the `device` table.
pub const DEV_DISK: u8 = 0;
pub const DEV_GPU: u8 = 1;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceInfo {
    /// ID in the `device` table and in the packed `dev` list.
    pub id: u32,
    pub kind: u8,
    pub name: String,
}

/// Live values that are shown but not stored.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Details {
    pub uptime_s: Option<u64>,
    pub cpu_mhz: Option<u32>,
    pub mem_reserved_kb: Option<u64>,
    pub mem_cached_kb: Option<u64>,
    pub disk_response_us: Option<u64>,
    pub gpu_name: Option<String>,
    pub gpu_driver: Option<String>,
    pub devices: Vec<DeviceInfo>,
    /// Use per logical processor in 0.01%. Filled only while `Shared::want_cores` is set.
    pub cores: Vec<u16>,
}

#[derive(Default)]
pub struct Live {
    /// Last 330 S1 rows, in the same packed form as the database.
    pub ring: VecDeque<Row>,
    pub now: Vec<Entry>,
    pub sys_now: SysVals,
    pub details: Details,
    /// Running process to app ID.
    pub procs: HashMap<ProcKey, u32>,
}

pub struct Shared {
    /// `None` when the data folder was refused: live view only, nothing is stored.
    pub data_dir: Option<PathBuf>,
    pub live: Mutex<Live>,
    pub apps: Mutex<Registry>,
    pub notices: Mutex<Vec<Notice>>,
    /// Query answers, each with its request ID. The UI takes them on `WM_QUERY_DONE`.
    pub replies: Mutex<Vec<(u64, Reply)>>,
    /// Controller window handle, 0 while there is none.
    pub ui_hwnd: AtomicIsize,
    pub recording: AtomicBool,
    /// Set while the per-core view is open.
    pub want_cores: AtomicBool,
    /// Set once by `spawn_writer`.
    pub writer: OnceLock<Sender<WriterMsg>>,
    /// Set once by whoever starts the sampler.
    pub sampler: OnceLock<Sender<SamplerCmd>>,
}

impl Shared {
    pub fn new(_data_dir: Option<PathBuf>) -> Arc<Shared> {
        todo!()
    }
}

/// A database read done on the writer thread. Each variant mirrors the `Db` function of the same name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Query {
    Graph {
        level: Level,
        from: i64,
        to: i64,
        buckets: u32,
        measure: Measure,
        /// One device instead of the total. Disk and GPU only.
        device: Option<u32>,
    },
    Rows {
        level: Level,
        from: i64,
        to: i64,
        max_rows: u32,
    },
    Moment {
        level: Level,
        t: i64,
    },
    Bounds,
}

#[allow(clippy::large_enum_variant)] // as `WriterMsg`
#[derive(Clone, PartialEq, Debug)]
pub enum Reply {
    Graph(Vec<Pt>),
    Rows(Vec<Row>),
    Moment(Option<(Row, Vec<Entry>)>),
    Bounds([Option<(i64, i64)>; 3]),
    /// The query could not be answered.
    Failed,
}

// A row is 432 bytes and one is sent per second: moving it beats a heap allocation.
#[allow(clippy::large_enum_variant)]
pub enum WriterMsg {
    NewApp {
        id: u32,
        path: String,
    },
    Row(Row),
    /// Query and its request ID.
    Query(Query, u64),
    Setting(String, String),
    Flush,
    Stop,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Notice {
    DbRecovered(PathBuf),
    DbTooNew(u32),
    /// The data folder is not under our control, so it is not used.
    FolderRefused(PathBuf),
    DiskLow,
    DiskOk,
    SourceOff(&'static str),
    HotkeyTaken,
}

/// Starts the writer thread, which owns the only database connection, and stores the sender in `shared.writer`.
pub fn spawn_writer(_shared: Arc<Shared>) -> (Sender<WriterMsg>, JoinHandle<()>) {
    todo!()
}
