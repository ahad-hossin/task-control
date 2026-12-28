//! Plain shared types. No Windows imports. Plan section 2; T1 owns this file and its tests.

use std::collections::HashSet;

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
pub const NF: usize = 19;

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
/// Frames shown, the time they took in us, and the frame time of the slowest 1% of each second
/// times the seconds of `A_FRAME_US`. All sums: FPS is `A_FRAMES * 1e6 / A_FRAME_US`, the slowest 1%
/// `A_SLOW_US * 1e6 / A_FRAME_US`. Left out: not measured.
pub const A_FRAMES: usize = 16;
pub const A_FRAME_US: usize = 17;
pub const A_SLOW_US: usize = 18;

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

/// One running process at the last tick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProcNow {
    pub key: ProcKey,
    /// Process ID of the parent as it was at the start; see `tree`.
    pub parent: u32,
    pub app: u32,
    /// Unit of `A_CPU`.
    pub cpu: u16,
    pub mem_kb: u64,
    /// Only while the table of processes is seen: see `Shared::want_procs`.
    pub more: Option<ProcMore>,
}

/// What else the sampler knows of a process: its use in this second, and what it has.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ProcMore {
    /// A thousandth of the unit of `A_CPU`, so that the sum of many small ones is right.
    pub cpu: u64,
    /// Bytes.
    pub read: u64,
    pub write: u64,
    pub rx: u64,
    pub tx: u64,
    /// Unit of `A_GPU`.
    pub gpu: u64,
    pub vram_kb: u64,
    pub threads: u32,
    pub handles: u32,
    /// As in `ProcRaw::base_priority`.
    pub prio: i32,
}

/// One line of the tree of an app.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TreeLine {
    /// Index into the slice given to `tree`.
    pub at: usize,
    pub depth: u8,
    /// The process is of the app that was asked for.
    pub own: bool,
}

/// Indentation stops growing here.
const MAX_DEPTH: u8 = 6;

/// The parent of each process and the children of each, as indexes into `procs`. A parent counts
/// only if it is there and did not start after its child: its ID may belong to a newer process.
/// Of several with this ID it is the last one that did not.
pub fn links(procs: &[ProcNow]) -> (Vec<Option<usize>>, Vec<Vec<usize>>) {
    let mut at: Vec<(u32, i64, usize)> = (procs.iter().enumerate())
        .map(|(i, p)| (p.key.pid, p.key.start, i))
        .collect();
    at.sort_unstable();
    let mut parent = vec![None; procs.len()];
    let mut children = vec![Vec::new(); procs.len()];
    for (i, p) in procs.iter().enumerate() {
        let after = at.partition_point(|a| (a.0, a.1) <= (p.parent, p.key.start));
        let found = after.checked_sub(1).map(|n| at[n]);
        if let Some((_, _, j)) = found.filter(|a| a.0 == p.parent && a.2 != i) {
            parent[i] = Some(j);
            children[j].push(i);
        }
    }
    (parent, children)
}

/// The processes of `app` with what they started. A parent of another app stands once, one level up,
/// above what it started. Every process is listed at most once, loops included. `apart`: those that
/// are not a part of what has started them, and are left out.
pub fn tree(procs: &[ProcNow], app: u32, apart: &[bool]) -> Vec<TreeLine> {
    let (parent, children) = links(procs);
    let own = |i: usize| procs[i].app == app;
    // An own process below another own one is listed there.
    let top = |i: usize| {
        let up = std::iter::successors(parent[i], |&j| parent[j]);
        own(i) && !up.take(procs.len()).any(own)
    };
    let mut seen = vec![false; procs.len()];
    let mut out = Vec::new();
    let walk = |root: usize, depth: u8, seen: &mut Vec<bool>, out: &mut Vec<TreeLine>| {
        let mut todo = vec![(root, depth)];
        while let Some((i, depth)) = todo.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            out.push(TreeLine {
                at: i,
                depth,
                own: own(i),
            });
            let below = (depth + 1).min(MAX_DEPTH);
            let part = children[i].iter().filter(|&&c| own(c) || !apart[c]);
            todo.extend(part.rev().map(|&c| (c, below)));
        }
    };
    for i in (0..procs.len()).filter(|&i| top(i)) {
        match parent[i] {
            None => walk(i, 0, &mut seen, &mut out),
            Some(p) if !seen[p] => {
                seen[p] = true;
                out.push(TreeLine {
                    at: p,
                    depth: 0,
                    own: false,
                });
                for &c in children[p].iter().filter(|&&c| top(c)) {
                    walk(c, 1, &mut seen, &mut out);
                }
            }
            // Listed with the others of its parent.
            Some(_) => {}
        }
    }
    // What is left of the app has only own processes above it, in a loop.
    for i in (0..procs.len()).filter(|&i| own(i)) {
        walk(i, 0, &mut seen, &mut out);
    }
    out
}

/// Keeps in `gone` the processes that have ended and that a running one came from, however far up,
/// so that it is still known what started what. `before` ran a moment ago, `now` runs.
pub fn keep_gone(gone: &mut Vec<ProcNow>, before: &[ProcNow], now: &[ProcNow]) {
    let runs: HashSet<ProcKey> = now.iter().map(|p| p.key).collect();
    gone.extend(before.iter().filter(|p| !runs.contains(&p.key)));
    let ended = gone.len();
    let mut all = std::mem::take(gone);
    all.extend_from_slice(now);
    let (parent, _) = links(&all);
    let mut needed = vec![false; ended];
    for i in ended..all.len() {
        let mut at = parent[i];
        // One that is marked has marked those above it.
        while let Some(j) = at.filter(|&j| j >= ended || !needed[j]) {
            if j >= ended {
                break; // it runs, and has its own turn
            }
            needed[j] = true;
            at = parent[j];
        }
    }
    let kept = all.iter().zip(&needed).filter(|k| *k.1).map(|k| *k.0);
    *gone = kept.collect();
}

/// `root` and everything it started, `root` first and then level by level. Empty when `root` does
/// not run.
pub fn below(procs: &[ProcNow], root: ProcKey) -> Vec<ProcKey> {
    let Some(first) = procs.iter().position(|p| p.key == root) else {
        return Vec::new();
    };
    let (_, children) = links(procs);
    let mut seen = vec![false; procs.len()];
    seen[first] = true;
    let mut order = vec![first];
    let mut next = 0;
    while let Some(&i) = order.get(next) {
        for &c in &children[i] {
            if !std::mem::replace(&mut seen[c], true) {
                order.push(c);
            }
        }
        next += 1;
    }
    order.into_iter().map(|i| procs[i].key).collect()
}

/// System values of one row. `n` is the seconds of recording covered. `None` is unknown, never zero.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct SysVals {
    pub n: u32,
    pub v: [Option<u64>; NS],
}

/// What apps did with one disk or graphics card.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct DevUse {
    /// ID in the `device` table.
    pub dev: u32,
    /// Seconds it is known for, which can be fewer than its row covers.
    pub secs: u32,
    /// App, and for a disk the bytes read and written, for a graphics card the sum of 0.01% per
    /// second and 0. App 0 is what could not be assigned to one. An app that is missing did
    /// nothing.
    pub apps: Vec<(u32, u64, u64)>,
}

/// One stored row. `dev` and `apps` are packed lists (see `pack`).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Row {
    pub t: i64,
    pub sys: SysVals,
    pub dev: Vec<u8>,
    pub apps: Vec<u8>,
    /// Packed `DevUse` of each device it is known for. Empty: of none.
    pub by_dev: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (ID, parent, app, start)
    fn procs(of: &[(u32, u32, u32, i64)]) -> Vec<ProcNow> {
        of.iter()
            .map(|&(pid, parent, app, start)| ProcNow {
                key: ProcKey { pid, start },
                parent,
                app,
                cpu: 0,
                mem_kb: 0,
                more: None,
            })
            .collect()
    }

    #[test]
    fn what_a_running_process_came_from_is_kept() {
        // 1 starts 2, which starts 3; 4 is alone.
        let all = procs(&[(1, 0, 9, 10), (2, 1, 5, 11), (3, 2, 6, 12), (4, 0, 7, 13)]);
        let mut gone = Vec::new();
        keep_gone(&mut gone, &all, &all[1..3]);
        let ids = |g: &[ProcNow]| g.iter().map(|p| p.key.pid).collect::<Vec<_>>();
        assert_eq!(ids(&gone), [1], "nobody came from 4");
        keep_gone(&mut gone, &all[1..3], &all[2..3]);
        assert_eq!(ids(&gone), [1, 2], "3 came from 1 by way of 2");
        // The ID of 2 belongs to a newer process now.
        let now = procs(&[(2, 0, 8, 50), (3, 2, 6, 12)]);
        keep_gone(&mut gone, &all[2..3], &now);
        assert_eq!(ids(&gone), [1, 2]);
        let mut both = now.clone();
        both.extend(&gone);
        assert_eq!(links(&both).0[1], Some(3));
        keep_gone(&mut gone, &now, &now[..1]);
        assert!(gone.is_empty(), "3 has ended too");
    }

    /// (ID, depth, own)
    fn lines(p: &[ProcNow], app: u32) -> Vec<(u32, u8, bool)> {
        tree(p, app, &vec![false; p.len()])
            .iter()
            .map(|l| (p[l.at].key.pid, l.depth, l.own))
            .collect()
    }

    fn ids(p: &[ProcNow], root: u32) -> Vec<u32> {
        let key = p.iter().find(|p| p.key.pid == root).unwrap().key;
        below(p, key).iter().map(|k| k.pid).collect()
    }

    #[test]
    fn foreign_parents_and_children() {
        // 1 (app 9) starts 2 and 3 of app 5; 2 starts 4 (app 7), which starts 5 (app 5); 6 is
        // another child of 1 and of another app, so it stays out.
        let p = procs(&[
            (1, 0, 9, 10),
            (2, 1, 5, 11),
            (3, 1, 5, 12),
            (4, 2, 7, 13),
            (5, 4, 5, 14),
            (6, 1, 7, 15),
            (8, 0, 5, 16),
        ]);
        assert_eq!(
            lines(&p, 5),
            [
                (1, 0, false),
                (2, 1, true),
                (4, 2, false),
                (5, 3, true),
                (3, 1, true),
                (8, 0, true),
            ]
        );
        assert_eq!(ids(&p, 1), [1, 2, 3, 6, 4, 5]);
        assert_eq!(ids(&p, 2), [2, 4, 5]);
        assert!(below(&p, ProcKey { pid: 2, start: 99 }).is_empty());
    }

    #[test]
    fn an_app_of_its_own_is_not_listed_with_what_has_started_it() {
        // 1 (app 5) starts 2 (app 7), which starts 3 (app 7) and 4 (app 5), and 5 (app 8).
        let p = procs(&[
            (1, 0, 5, 10),
            (2, 1, 7, 11),
            (3, 2, 7, 12),
            (4, 2, 5, 13),
            (5, 1, 8, 14),
        ]);
        let apart = [false, true, false, true, false];
        let ids = |app| -> Vec<(u32, bool)> {
            let all = tree(&p, app, &apart);
            all.iter().map(|l| (p[l.at].key.pid, l.own)).collect()
        };
        assert_eq!(ids(5), [(1, true), (5, false), (4, true)]);
        // Of the other one it is still told what has started it.
        assert_eq!(ids(7), [(1, false), (2, true), (3, true)]);
    }

    #[test]
    fn a_reused_parent_id_is_no_parent() {
        // ID 1 now belongs to a process that started after its "child".
        let p = procs(&[(1, 0, 9, 20), (2, 1, 5, 10)]);
        assert_eq!(lines(&p, 5), [(2, 0, true)]);
        assert_eq!(ids(&p, 1), [1]);
    }

    #[test]
    fn loops_end() {
        // Possible only with equal start times. Also a process that names itself.
        let p = procs(&[(1, 2, 5, 10), (2, 1, 5, 10), (3, 3, 5, 10)]);
        assert_eq!(lines(&p, 5), [(3, 0, true), (1, 0, true), (2, 1, true)]);
        assert_eq!(ids(&p, 1), [1, 2]);
        let p = procs(&[(1, 2, 9, 10), (2, 1, 9, 10), (3, 1, 5, 10)]);
        assert_eq!(lines(&p, 5), [(1, 0, false), (3, 1, true)]);
    }

    #[test]
    fn the_indent_is_capped() {
        let chain: Vec<_> = (1..=10).map(|i| (i, i - 1, 5, i64::from(i))).collect();
        let p = procs(&chain);
        let depths: Vec<u8> = tree(&p, 5, &[false; 10]).iter().map(|l| l.depth).collect();
        assert_eq!(depths, [0, 1, 2, 3, 4, 5, 6, 6, 6, 6]);
    }
}
