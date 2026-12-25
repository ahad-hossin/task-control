# Phase 1 plan: Recorder and Monitor

**Goal:** a recorder that runs in the tray, stores permanent history, and shows it on the Monitor screen.

**Architecture:** one elevated Rust process. A sampler thread builds one packed row per second, a writer thread
owns the SQLite database, and a Direct2D window exists only while it is open.

**Stack:** Rust 1.97 (MSVC), `windows` 0.101.0, `rusqlite` 0.43 with bundled SQLite.

Spec: [design](../specs/2026-12-26-task-control-design.md). UI: [notes](../../ui-notes.md).
Each task is done by one coding agent run. Its proof must pass before the next task that depends on it starts.

## 0. Global rules

- **Git.** One branch and one pull request per task, named like `feat/pack-format`, assigned to the milestone
  "Phase 1: Recorder and Monitor". The commit message given in the task is the pull request title. Merge by squash,
  only after CI passes and the task's proof is shown. Everything uses the repository's configured identity
  (`ahad-hossin`), with no `Co-Authored-By`, "Generated with" or other Claude credit in commits or pull requests.
- **Tests on CI and on this PC.** CI has no real GPU and is not timing-stable. Tests that need this PC's hardware,
  measure speed, or need admin rights are `#[ignore]`, and their output goes in the pull request.
- **Dependencies.** Only `windows = 0.101.0` and `rusqlite = 0.43` (feature `bundled`). No build script, no manifest, no resource file in phase 1.
- **Crate shape.** A library plus a thin binary, so `cargo test --lib` runs without elevation. Only T0 touches `Cargo.toml` and `src/lib.rs` (it declares every module and creates stub files).
- **Paths.** Source in `Z:\Claude\Task Control`. Data in `C:\ProgramData\Task Control` (`history.db`, `lock`). Tests use a temp folder, never ProgramData.
- **Units, everywhere.** Percent values are integers in 0.01% of the whole machine (0..10000). Memory and VRAM are KiB. Disk and network are bytes within the step. Time `t` is Unix seconds UTC at the start of the step.
- **Unknown is never zero.** System values are `Option`; `None` is stored as SQL NULL and drawn as "no data".
- **Unsafe Windows calls.** Every hand-declared struct gets a `size_of`/offset assertion test. Every call result is checked; a failing source is switched off after 3 failures in a row and retried every 60 s (spec section 13).
- **Elevated tests.** Tests that need admin are `#[ignore]` and run with `cargo test --lib -- --ignored` from an admin prompt.

## 1. File map

All under `Z:\Claude\Task Control\`.

| File | One responsibility | Public interface |
|---|---|---|
| `Cargo.toml` | Package, release profile (copied from the spike), features | — |
| `src/main.rs` | Entry point | calls `taskcontrol::app::run()` |
| `src/lib.rs` | Module list | `pub mod` for each file below |
| `src/app.rs` | Argument handling and thread start/stop order | `pub fn run() -> i32`; args: none, `--headless`, `--dbinfo`, `--dpi <n>`, `--data <dir>` |
| `src/model.rs` | Plain shared types, no Windows imports | `ProcKey`, `Measure`, `Level`, `Entry`, `SysVals`, `Row`, field constants (section 2) |
| `src/pack.rs` | Packed list byte format | `encode(&[Entry], full: bool) -> Vec<u8>`, `decode(&[u8]) -> Result<(bool, Vec<Entry>), PackError>`, `put_varint`, `get_varint` |
| `src/rollup.rs` | Pure aggregation and reconstruction | `reconstruct(rows: &[Row], carry: bool) -> Vec<Vec<Entry>>`, `rollup(rows: &[Row], bucket_t: i64, carry: bool) -> Row`, `sparse(last: &mut HashMap<u32, Entry>, cur: &[Entry], full: bool) -> Vec<Entry>` |
| `src/db.rs` | SQLite storage, recovery, rollup, pruning, range queries | `Db`, `OpenOutcome`, `open`, `write_rows`, `roll_and_prune`, `graph`, `rows`, `moment`, `bounds`, `pick_level`, `disk_ok`, settings and app/device table functions (T3) |
| `src/sample/mod.rs` | Sampler thread loop and tick timing | `spawn(ctx) -> JoinHandle`, `SamplerCmd { Suspend, Resume, ClockChanged, Stop }`, `tick_time(wall, last_t) -> TickTime` |
| `src/sample/nt.rs` | Raw process snapshot | `Snapshot::take(&mut self) -> Result<&[ProcRaw]>`, `ProcRaw` |
| `src/sample/delta.rs` | Pure counter delta rules | `delta(prev: Option<u64>, cur: u64, started_in_interval: bool) -> u64`, `ProcState`, `diff(prev, cur, prev_time) -> Vec<ProcDelta>` |
| `src/sample/sys.rs` | CPU, memory and network totals | `SysProbe::new()`, `SysProbe::read(&mut self) -> SysRaw` |
| `src/sample/disk.rs` | Per-disk counters | `Disks::refresh()`, `Disks::read() -> Vec<DiskRaw>` |
| `src/sample/gpu.rs` | Adapter and per-process GPU and VRAM | `Gpus::refresh()`, `Gpus::read_total() -> Vec<GpuRaw>`, `Gpus::read_process(HANDLE) -> Option<(u64 running_100ns_max_node, u64 vram_bytes)>` |
| `src/etw.rs` | Kernel trace session, bytes per process ID | `NetTrace::start() -> Result<NetTrace>`, `drain() -> Vec<(u32, u64, u64)>`, `stop()`, `stop_orphan()` |
| `src/apps.rs` | Path to app: ID, name, publisher, type, icon pixels | `Registry`, `intern(path) -> u32`, `meta(id) -> AppMeta`, `resolve_info(path) -> (name, publisher, size, mtime)`, `icon_bgra(path, px) -> Option<Vec<u8>>`, `windows_pids() -> HashSet<u32>`, `kind(path, has_window) -> AppKind` |
| `src/recorder.rs` | Joins sampler output into rows, live ring, writer thread | `Live`, `Shared`, `WriterMsg`, `spawn_writer(shared) -> (Sender<WriterMsg>, JoinHandle)`, `Notice` |
| `src/single.rs` | Single copy, show event, elevation, privilege | `Start { Run(Guard), Signalled, Relaunched }`, `start() -> Start`, `Guard::show_event() -> HANDLE`, `enable_debug_privilege()` |
| `src/ui/mod.rs` | Controller window: tray, hotkey, power, clock, Explorer, show/hide | `run_message_loop(shared) -> i32`, `WM_TICK`, `WM_NOTICE`, `WM_QUERY_DONE` |
| `src/ui/window.rs` | Main window lifetime, title bar, hit test, scaling, input routing | `Window::open(shared, dpi_override)`, `Window::close()` |
| `src/ui/gfx.rs` | Direct2D and DirectWrite resources and draw helpers | `Gfx::new(hwnd, dpi)`, `begin`, `end -> bool /*recreate*/`, `text`, `text_width`, `rrect`, `line`, `icon`, `bitmap`, `gradient_fill` |
| `src/ui/theme.rs` | Colors for light and dark, accents | `Theme`, `Mode { Light, Dark, System }`, `Accent`, `resolve(mode, accent) -> Theme`, `system_is_dark()` |
| `src/ui/icons.rs` | Android vector parser | `parse(xml: &str) -> Result<Icon, IconError>`, `Icon { paths: Vec<IconPath> }`, `IconPath { segs: Vec<Seg>, stroke: Option<f32>, fill: bool, even_odd: bool }`, `ICONS: &[(&str, &str)]` |
| `src/ui/widgets.rs` | Per-frame widget list, hit test, focus, menu, text box | `Widget { id, rect, role, name, value, action }`, `Ui::add`, `hit`, `focus_next`, `Menu`, `TextBox` |
| `src/ui/fmt.rs` | Number and time text | `pct(u64) -> String`, `bytes(u64)`, `rate(u64)`, `axis_time(t, span)`, `parse_local(&str) -> Option<i64>` |
| `src/ui/graph.rs` | Downsampling, scale, graph drawing | `Pt { t, avg, peak, n }`, `downsample(&[Pt], n) -> Vec<Pt>`, `scale(&[Pt], Measure) -> Scale`, `Scale::y(v) -> f32`, `draw(...)` |
| `src/ui/monitor.rs` | Monitor screen layout, tabs, details line, view state | `Monitor`, `View { measure, range, pinned, device }`, `layout`, `draw`, `on_event` |
| `src/ui/timebar.rs` | Period button, time menu, range slider, zoom, pin, tooltip | `draw`, `on_event`, `Range { Live(secs), Fixed(from, to) }` |
| `src/ui/list.rs` | App list, search, sort, pause, mini graphs | `draw`, `on_event`, `sort_rows(&mut [RowVm], SortBy)`, `filter(&[RowVm], &str)` |
| `src/ui/uia.rs` | Screen reader provider over the widget list | `handle_getobject(hwnd, wparam, lparam, &Ui) -> Option<LRESULT>`, `disconnect(hwnd)` |
| `assets/icons/*.xml` | Icons in use | — |
| `assets/fonts/Roboto-{400,500,700}.ttf`, `assets/fonts/LICENSE.txt` | Embedded font | — |
| `tools/budget.ps1`, `tools/soak.ps1`, `tools/shots.ps1` | Measurement scripts | section 5 |

## 2. Shared formats (T1 owns these; nobody else redefines them)

```rust
// model.rs
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ProcKey { pub pid: u32, pub start: i64 }      // start = CreateTime, 100 ns, UTC

#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Measure { Cpu, Mem, Disk, Gpu, Net, Procs }
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Level { S1, M1, M5 }   // secs(): 1, 60, 300; table(): "s1","m1","m5"

pub const NF: usize = 16;
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Entry { pub id: u32, pub mask: u32, pub v: [u64; NF] }   // bit i of mask set <=> v[i] present

// App fields (bit numbers; 15 and above are reserved for later phases)
pub const A_CPU: usize = 0;  pub const A_MEM: usize = 1;  pub const A_DISK_R: usize = 2; pub const A_DISK_W: usize = 3;
pub const A_GPU: usize = 4;  pub const A_VRAM: usize = 5; pub const A_NET_RX: usize = 6; pub const A_NET_TX: usize = 7;
pub const A_PROCS: usize = 8; pub const A_CPU_PK: usize = 9; pub const A_MEM_PK: usize = 10; pub const A_GPU_PK: usize = 11;
pub const A_VRAM_PK: usize = 12; pub const A_DISK_PK: usize = 13; pub const A_NET_PK: usize = 14;
// Device fields
pub const D_DISK_R: usize = 0; pub const D_DISK_W: usize = 1; pub const D_DISK_ACT: usize = 2; pub const D_DISK_ACT_PK: usize = 3;
pub const D_GPU: usize = 4; pub const D_GPU_PK: usize = 5; pub const D_VRAM: usize = 6; pub const D_VRAM_PK: usize = 7;
pub const D_VRAM_TOTAL: usize = 8; pub const D_DISK_PK: usize = 9;

pub const NS: usize = 23;
pub const SYS_COLS: [&str; NS] = ["cpu","cpu_pk","mem","mem_pk","mem_total","commit_kb","disk_r","disk_w","disk_pk",
  "disk_act","disk_act_pk","gpu","gpu_pk","vram","vram_pk","vram_total","net_rx","net_tx","net_pk",
  "procs","procs_pk","threads","handles"];
pub enum Kind { Avg(Option<usize> /*index of its peak column*/), Peak, Sum, Max }
pub const SYS_KIND: [Kind; NS];   // cpu Avg(1), mem Avg(3), disk_act Avg(10), gpu Avg(12), vram Avg(14), procs Avg(20),
                                  // commit_kb/threads/handles Avg(None), *_pk Peak, disk_r/disk_w/net_rx/net_tx Sum,
                                  // mem_total/vram_total Max
#[derive(Clone, PartialEq, Debug, Default)]
pub struct SysVals { pub n: u32, pub v: [Option<u64>; NS] }     // n = seconds of recording covered
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Row { pub t: i64, pub sys: SysVals, pub dev: Vec<u8>, pub apps: Vec<u8> }
```

**Packed list bytes** (used for both `apps` and `dev`):

```
byte 0      format version = 1
byte 1      flags: bit 0 = full list
varint      entry count
per entry:  varint id, varint mask, then one unsigned LEB128 varint per set mask bit, lowest bit first
```

Rules that keep old data readable (spec section 18, last paragraph):
- Every field is exactly one varint, so a reader skips fields whose bit it does not know.
- New fields take new bits. The version byte changes only if the structure changes; an unknown version returns `PackError::Version(n)` and the row is shown with system values only.
- In a level S1 list that is not full, a missing `A_MEM`, `A_VRAM` or `A_PROCS` means "unchanged since the last entry for this app". Everywhere else, missing means 0. An app that exits is written once with `A_PROCS` present and 0.
- Zero values are not written, except the exit marker.

**SQL schema, version 1**

```sql
PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-512; PRAGMA wal_autocheckpoint=256;
PRAGMA application_id=0x54434C31; PRAGMA user_version=1;
CREATE TABLE meta(key TEXT PRIMARY KEY, value) WITHOUT ROWID;      -- settings, 'clean', 'm1_done', 'm5_done', 'recovered_from'
CREATE TABLE app(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE COLLATE NOCASE, name TEXT, publisher TEXT,
                 file_size INTEGER, file_mtime INTEGER, first_seen INTEGER NOT NULL);
CREATE TABLE device(id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, key TEXT NOT NULL, name TEXT, UNIQUE(kind,key));
-- one table per level: s1, m1, m5, identical columns
CREATE TABLE s1(t INTEGER PRIMARY KEY, n INTEGER NOT NULL, <each SYS_COLS name> INTEGER, dev BLOB NOT NULL, apps BLOB NOT NULL) WITHOUT ROWID;
```

The 23 system columns are generated from `SYS_COLS`, so the list exists once.

**Interfaces in code win.** The stubs merged with T0 fix the exact names and signatures. Where they differ from this
plan, follow the code.

## 3. Tasks

Parallel groups are in section 4. Each task: files, consumes, produces, steps, tests, proof, commit.

### T0. Scaffold
- **Files:** `Cargo.toml`, `src/main.rs`, `src/lib.rs`, a stub for every file in the map (types and functions with `todo!()` bodies where a later task owns them).
- **Steps:**
  1. Package name `taskcontrol`, edition 2021, release profile copied from the spike (`opt-level="s"`, `lto`, `codegen-units=1`, `panic="abort"`, `strip`).
  2. `windows` features: `Win32_Foundation, Win32_Security, Win32_Security_Authorization, Win32_Storage_FileSystem, Win32_System_Com, Win32_System_Ole, Win32_System_Variant, Win32_System_Diagnostics_Etw, Win32_System_Time, Win32_System_IO, Win32_System_Ioctl, Win32_System_LibraryLoader, Win32_System_Power, Win32_System_ProcessStatus, Win32_System_SystemInformation, Win32_System_Threading, Win32_System_WindowsProgramming, Win32_NetworkManagement_IpHelper, Win32_NetworkManagement_Ndis, Win32_Graphics_Direct2D, Win32_Graphics_Direct2D_Common, Win32_Graphics_DirectWrite, Win32_Graphics_Dxgi_Common, Win32_Graphics_Gdi, Win32_Graphics_Dwm, Win32_UI_WindowsAndMessaging, Win32_UI_Shell, Win32_UI_HiDpi, Win32_UI_Input_KeyboardAndMouse, Win32_UI_Controls, Win32_UI_Accessibility, Wdk_System_SystemInformation, Wdk_Graphics_Direct3D`. (`OpenTraceW` is gated on `Win32_System_Time`, `GetIfTable2` on `Win32_NetworkManagement_Ndis`, the UIA provider traits on Com, Ole and Variant: all checked in the crate.) If the compiler names another gate, add it here only.
  3. `rusqlite = { version = "0.43", features = ["bundled"] }`.
  4. `.github/workflows/ci.yml`: on pull requests and pushes to `main`, `windows-latest`, `permissions: contents: read`,
     cancel superseded runs, cargo cache. Steps: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
     `cargo test --lib`, `cargo build --release`. Stubs are allowed as `dead_code` in `lib.rs` until T21 removes that.
  5. Commit `Cargo.lock`.
- **Proof:** `cargo build --release` succeeds; `cargo test --lib` reports 0 failed; the CI run on the pull request is green.
- **Commit:** `chore: scaffold crate and module stubs`

### T1. Model and packed format
- **Files:** `src/model.rs`, `src/pack.rs`. **Consumes:** nothing. **Produces:** section 2.
- **Tests (pack.rs):**
  1. Varints: 0 gives `[00]`; 127 gives `[7F]`; 128 gives `[80 01]`; 300 gives `[AC 02]`; `u64::MAX` is 10 bytes and round-trips.
  2. `encode(&[Entry{id:5, cpu=120, mem=2048, procs=3}], true)` equals `01 01 01 05 83 02 78 80 10 03`.
  3. Round trip of 200 entries with pseudo-random masks and values (fixed seed, plain LCG) returns equal entries and the same `full` flag.
  4. Unknown field: bytes `01 01 01 05 83 82 40 78 80 10 03 2A` (mask adds bit 20, extra varint `2A`) decode to the same entry as test 2 with bit 20 dropped, no error.
  5. Version byte 9 returns `Err(PackError::Version(9))`.
  6. Every proper prefix of the test 3 blob returns `Err(PackError::Truncated)` and never panics.
  7. Exit marker: entry with mask `1<<A_PROCS` and value 0 round-trips with the bit still set.
- **Proof:** `cargo test --lib pack` shows 7 passed.
- **Commit:** `feat: add shared model and packed list format`

### T2. Rollup, reconstruction and sparse emission
- **Files:** `src/rollup.rs`. **Consumes:** T1.
- **Algorithms:**
  - `reconstruct(rows, carry)`: walk rows in order with a state map per app. With `carry` (S1 input), missing `A_MEM`, `A_VRAM`, `A_PROCS` take the state value and a full row resets the state. If the first row is not full, start from an empty state. Returns the complete entry list per row.
  - `rollup(rows, bucket_t, carry)`: `n = Σ n`. Avg fields: `round(Σ value×n / Σ n)` over the bucket's `Σ n`, so an app present for half the bucket has half the average. Peak fields: max of the input peak, or of the value itself when the input has no peak bit (S1). Sum fields: sum. `A_DISK_PK` = max over rows of `(disk_r+disk_w)/n`; `A_NET_PK` likewise. System values follow `SYS_KIND`; a `None` input is left out of the average; all `None` gives `None`. Device entries roll up by the same rule. Output is a full list; zero fields are dropped.
  - `sparse(last, cur, full)`: emit an app when `full`; or any of cpu, disk, gpu, net is non-zero; or `A_PROCS` changed; or memory or VRAM differs from the last emitted value by more than 1%; or it is in `last` but not in `cur` (emit the exit marker and remove it). Memory, VRAM and process count are written only when they changed or the row is full. Updates `last`.
- **Tests:**
  1. S1 rows at t=600, 601, 602, n=1 each. App 7: row 0 full with cpu 100, mem 1000, procs 1, disk_r 10; row 1 not full with cpu 300 only; row 2 has no entry. `rollup(.., 600, true)`: cpu 133, cpu_pk 300, mem 1000, mem_pk 1000, procs 1, disk_r 10, disk_pk 10, `sys.n == 3`, `t == 600`.
  2. Same, but row 2 holds the exit marker: mem 667, mem_pk 1000, procs 1 (rounded from 2/3).
  3. System: cpu `Some(1000)`, `Some(3000)`, `None`: cpu 2000, cpu_pk 3000. All `None`: `None`. net_rx 5 and 7: 12.
  4. M1 to M5 (`carry=false`): rows with n=60 and n=30, cpu 1000 and 4000, cpu_pk 5000 and 4500: cpu 2000, cpu_pk 5000, n 90.
  5. `sparse`: mem 1000 then 1005 gives no entry; 1000 then 1011 gives an entry with mem 1011; cpu 1 gives an entry without the mem bit; app gone gives the exit marker once and nothing on the next call.
  6. `reconstruct` on test 1 rows returns mem 1000 for app 7 in all three rows.
- **Proof:** `cargo test --lib rollup` shows 6 passed.
- **Commit:** `feat: add rollup, reconstruction and sparse emission`

### T3. Database
- **Files:** `src/db.rs`. **Consumes:** T1, T2.
- **Interface:**
```rust
pub enum OpenOutcome { Opened, Created, Recovered { kept: PathBuf }, TooNew(u32) }
pub fn open(dir: &Path) -> rusqlite::Result<(Option<Db>, OpenOutcome)>;   // None only for TooNew
impl Db {
  pub fn load_apps(&self) -> Result<Vec<(u32, String, Option<String>, Option<String>)>>;
  pub fn insert_app(&self, id: u32, path: &str, now: i64) -> Result<()>;
  pub fn set_app_info(&self, id: u32, name: &str, publisher: &str, size: u64, mtime: i64) -> Result<()>;
  pub fn device_id(&self, kind: u8, key: &str, name: &str) -> Result<u32>;
  pub fn write_rows(&mut self, level: Level, rows: &[Row]) -> Result<()>;      // one transaction, INSERT OR REPLACE
  pub fn roll_and_prune(&mut self, now: i64) -> Result<()>;
  pub fn bounds(&self) -> Result<[Option<(i64, i64)>; 3]>;                       // oldest, newest per level
  pub fn graph(&self, level: Level, from: i64, to: i64, buckets: u32, measure: Measure, device: Option<u32>) -> Result<Vec<Pt>>;
  pub fn rows(&self, level: Level, from: i64, to: i64, max_rows: u32) -> Result<Vec<Row>>;
  pub fn moment(&self, level: Level, t: i64) -> Result<Option<(Row, Vec<Entry>)>>;
  pub fn get_setting(&self, key: &str) -> Result<Option<String>>;  pub fn set_setting(&self, key: &str, v: &str) -> Result<()>;
  pub fn size_bytes(&self) -> u64;  pub fn close_clean(self);
  pub fn is_corruption(e: &rusqlite::Error) -> bool;                             // SQLITE_CORRUPT, SQLITE_NOTADB
}
pub fn pick_level(from: i64, to: i64, oldest: [Option<i64>; 3]) -> Level;
pub fn disk_ok(free_bytes: u64, was_ok: bool) -> bool;   // stop below 1 GiB, resume at 1.1 GiB or more
```
- **Steps:**
  1. `open`: create the folder if missing. Open `history.db`. If opening fails, or `application_id` is wrong, or `meta.clean` is not `1` and `PRAGMA quick_check(1)` is not `ok`: close, rename `history.db`, `-wal` and `-shm` to `history.damaged-YYYYMMDD-HHMMSS.db*`, create a new file, store `recovered_from`, return `Recovered`. If `user_version` is above 1: return `TooNew` and touch nothing. Set `meta.clean=0` after a good open; `close_clean` commits, runs `wal_checkpoint(TRUNCATE)`, sets `clean=1`.
  2. `roll_and_prune`, in this order:
     a. Transaction A: for each complete minute after `m1_done` that has S1 rows and ends at or before `now-5`, write `rollup(rows, minute, true)` into `m1` with REPLACE; set `m1_done`. Then the same from `m1` into `m5` for complete 5-minute buckets (`carry=false`); set `m5_done`. Commit.
     b. Read `m1_done` and `m5_done` back from the database.
     c. Transaction B: `DELETE FROM s1 WHERE t < min(now-259200, m1_done)`; `DELETE FROM m1 WHERE t < min(now-2592000, m5_done)`. Commit. Deleting can therefore never pass what a committed rollup covers.
     d. At start, the same function catches up any minutes left unrolled by a crash (bounded to 3 days of S1).
  3. Clock moved back: `write_rows` receives a row with `t` at or before the newest stored. It is written with REPLACE, and `m1_done`/`m5_done` are lowered to the start of that row's minute and 5-minute bucket, so those buckets are rolled again. No bulk delete: a clock reset to an old year must not erase history.
  4. `graph`: `SELECT (t-?from)*?buckets/(?to-?from) b, min(t), sum(col*n)/sum(n), max(coalesce(col_pk, col)), sum(n) ... GROUP BY b`; for Sum columns `sum(col)/sum(n)`, a rate per second. Disk is `disk_r+disk_w` with peak `disk_pk`, Net is `net_rx+net_tx` with peak `net_pk`; at S1 the peak is the value itself. With a `device`, decode the `dev` lists in range and bucket them in Rust. NULL rows give no point.
  5. `rows`: at S1 returns every row in range. At M1 and M5 returns at most `max_rows` evenly spaced rows (`shortcut: mini graphs on long ranges sample rows instead of aggregating them, upgrade if spikes are missed`).
  6. `moment`: at S1, load from the last full row at or before `t` (at most 61 rows) and `reconstruct`. At M1 and M5, decode the row whose bucket contains `t`.
  7. Schema upgrades: `open` has one `migrate(from)` match with only the version 1 arm. The copy to `history.v<N>.bak` before altering is written with the first real migration; note this in a comment.
- **Tests (temp folder):**
  1. `pick_level`: span 10800 with S1 covering gives S1; 10801 gives M1; 2592000 gives M1; 2592001 gives M5; span 300 with oldest S1 newer than `from` gives M1; all three empty gives S1.
  2. `disk_ok`: (2 GiB, true) true; (1 GiB − 1, true) false; (1.05 GiB, false) false; (1.1 GiB, false) true.
  3. Write 180 S1 rows for t=6000..6179 with cpu = t mod 100; `roll_and_prune(6200)`: m1 has 3 rows (6000, 6060, 6120), each `n=60`, cpu equal to the hand-computed mean; s1 still has 180 rows.
  4. Rollup before deletion: 10 S1 rows 4 days old inside one minute, `roll_and_prune(now)`: the m1 row exists and s1 has 0 of those rows. Then a variant where transaction A is made to fail (drop table `m1` first): s1 keeps all 10 rows and the function returns `Err`.
  5. Clock back: write t=1000..1059, roll, then write t=1030 with cpu 9999: s1 row 1030 has cpu 9999, `m1_done <= 960+60`, and after the next roll m1 row 1020 reflects it.
  6. Damaged file: write 4096 bytes of `0xFF` as `history.db`; `open` returns `Recovered`, the kept file exists with the same bytes, and the new database accepts a row.
  7. Newer file: set `user_version=2`; `open` returns `TooNew(2)` and the file is byte-identical afterwards.
  8. `moment` at S1 on the T2 test 1 rows at t=602 gives app 7 with mem 1000 and cpu 0.
  9. `graph` with a gap: rows at 0..9 and 20..29, 30 buckets: no point for buckets 10..19.
- **Proof:** `cargo test --lib db` shows 9 passed.
- **Commit:** `feat: add history database with rollup, pruning and recovery`

### T4. Process snapshot and delta rules
- **Files:** `src/sample/nt.rs`, `src/sample/delta.rs`. **Consumes:** T1.
- **Struct (the crate's `SYSTEM_PROCESS_INFORMATION` hides the fields we need in `Reserved1` and `Reserved7`; its offsets for `ImageName` 56, `UniqueProcessId` 80 and total size 256 match this layout):**
```rust
#[repr(C)] pub struct Spi {            // x64
  pub next: u32, pub threads: u32, pub ws_private: i64, pub hard_faults: u32, pub threads_hwm: u32,
  pub cycles: u64, pub create_time: i64, pub user_time: i64, pub kernel_time: i64,       // offsets 24, 32, 40, 48
  pub image_name: UNICODE_STRING, pub base_priority: i32, pub pid: usize, pub parent: usize,   // 56, 72, 80, 88
  pub handles: u32, pub session: u32, pub key: usize, pub peak_vsize: usize, pub vsize: usize,
  pub page_faults: u32, pub peak_ws: usize, pub ws: usize, pub q: [usize; 4],
  pub pagefile: usize, pub peak_pagefile: usize, pub private_pages: usize,
  pub read_ops: i64, pub write_ops: i64, pub other_ops: i64, pub read_bytes: i64, pub write_bytes: i64, pub other_bytes: i64, // 208..256
}
pub struct ProcRaw { pub key: ProcKey, pub image: String, pub cpu_100ns: u64, pub mem_kb: u64, pub read: Option<u64>, pub write: Option<u64>,
                     pub threads: u32, pub handles: u32 }
```
- **Steps:**
  1. `Snapshot::take`: reuse one `Vec<u64>` buffer, grow on `STATUS_INFO_LENGTH_MISMATCH` as the spike does, walk by `next`, bounds-check every offset against the returned length, skip process ID 0. Memory is `ws_private`.
  2. Real disk bytes: `read_bytes` and `write_bytes` count every kind of I/O, network included. When elevated, use
     class 148 (`SystemFullProcessInformation`). Its records hold `SYSTEM_EXTENDED_THREAD_INFORMATION` entries (declare
     it and assert the size) followed by `SYSTEM_PROCESS_INFORMATION_EXTENSION`, which starts with
     `PROCESS_DISK_COUNTERS { BytesRead, BytesWritten, ... }`. `ProcRaw.read` and `write` come from there. Without
     admin, or if the call fails, they are `None` and per-app disk use is shown as unknown.
     Layouts were checked in System Informer's `phnt/include/ntexapi.h`.
  3. Sanity: reject the snapshot (return `Err`, keep the previous one) if it has fewer than 3 entries, an offset leaves the buffer, or the walk exceeds 100000 entries.
  4. `delta(prev, cur, started_in_interval)`: `prev == None` and started in the interval gives `cur`; `prev == None` otherwise gives 0 (baseline only); `cur < prev` gives 0 (counter went backwards: new baseline, never a negative or wrapped value); else `cur - prev`.
  5. `diff`: identity is `ProcKey`. A process ID with a different start time is an exit plus a start. A process started in the interval is one with `start >= prev_snapshot_filetime`. An exited process's last partial interval is not counted (it cannot be read); its state is dropped. CPU delta is clamped to `elapsed × cores × 1.05`.
- **Tests:**
  1. `size_of::<Spi>() == 256`; offsets of `create_time`, `image_name`, `pid`, `read_bytes` are 32, 56, 80, 232.
  2. `delta`: (None, 500, true) 500; (None, 500, false) 0; (Some(900), 400, false) 0; (Some(400), 900, false) 500.
  3. `diff`: prev {pid 10 start 1, cpu 100}; cur {pid 10 start 2, cpu 30} with prev snapshot time 1.5: one exit for (10,1) and one delta of 30 for (10,2).
  4. Clamp: elapsed 1 s, 4 cores, cpu delta of 9 s gives 4.2 s.
  5. Live: the snapshot contains this process, and its `create_time` equals `GetProcessTimes` creation time exactly.
  6. Ignored (speed): 60 snapshots, median under 10 ms (the spike measured 3.5 ms).
  7. Ignored (admin): write and flush a 64 MiB file, and send 64 MiB over loopback TCP. `write` grows by 64 to 80 MiB
     for this process, so the network part is not counted.
- **Proof:** `cargo test --lib sample::` shows these passing.
- **Commit:** `feat: add process snapshot and counter delta rules`

### T5. System totals and disks
- **Files:** `src/sample/sys.rs`, `src/sample/disk.rs`. **Consumes:** T1.
- **Steps:**
  1. CPU: `GetSystemTimes`; busy = 1 − Δidle / (Δkernel + Δuser).
  2. Memory: `GetPerformanceInfo` for physical total and available, commit total, handle count; used = total − available. `GetPhysicallyInstalledSystemMemory` once for hardware reserved.
  3. Network: `GetIfTable2`, sum `InOctets`/`OutOctets` over rows with the hardware-interface flag set and status up, `FreeMibTable` every time. Delta rule from T4 per interface LUID; an interface that appears is a baseline.
  4. Disks: open `\\.\PhysicalDrive0..31` with access 0 and keep the handles (closing them can switch the counters off). `IOCTL_DISK_PERFORMANCE` each second. Active time = 1 − ΔIdleTime / ΔQueryTime. A failing drive is closed and dropped (drive removed). `refresh()` every 60 s finds new drives. Stable key and name from `IOCTL_STORAGE_QUERY_PROPERTY` (model plus serial).
  5. Uptime from `GetTickCount64`.
  6. Per-core use: `NtQuerySystemInformation(SystemProcessorPerformanceInformation)`, read only while the per-core view
     is open. Cached memory: class 80 (`SystemMemoryListInformation`), standby pages from `PageCountByPriority` plus
     modified pages. If either call fails, that part is hidden.
- **Tests:**
  1. Pure `cpu_busy(idle, kernel, user deltas)`: (50, 100, 0) gives 5000; (0, 0, 0) gives `None`.
  2. Pure `active(d_idle, d_query)`: (250, 1000) gives 7500; idle above query gives 0.
  3. Live: two reads 200 ms apart give cpu within 0..=10000, used memory below total, at least one disk.
  4. Live: 1000 `read()` calls leave the process handle count unchanged (±2).
- **Proof:** `cargo test --lib sample::sys sample::disk` passes.
- **Commit:** `feat: add cpu, memory, network and disk probes`

### T6. GPU and VRAM
- **Files:** `src/sample/gpu.rs`. **Consumes:** T1. Start from the spike's working calls.
- **Steps:**
  1. `refresh()` at start, on `WM_DISPLAYCHANGE` and every 60 s: `D3DKMTEnumAdapters2`, then `D3DKMTCloseAdapter` on every returned adapter handle (the spike leaks them). Keep LUID, node count, segment count. Skip software adapters (`KMTQAITYPE_ADAPTERTYPE`). Name from `KMTQAITYPE_ADAPTERREGISTRYINFO.AdapterString`, driver version from `KMTQAITYPE_DRIVERVERSION`.
  2. Total use: `D3DKMT_QUERYSTATISTICS_NODE` per node, `NodeInformation.GlobalInformation.RunningTime` delta over elapsed; adapter value is the busiest node.
  3. VRAM: `D3DKMT_QUERYSTATISTICS_SEGMENT` per segment; used = Σ `BytesResident`, total = Σ `CommitLimit`, over segments with `Aperture == 0`. An adapter with no such segment has VRAM `None`.
  4. Per process: `PROCESS_NODE` running time (busiest node) and `PROCESS_SEGMENT.BytesCommitted` over the same segments. Read the union with `read_volatile` as the spike does.
  5. Sanity: use above 100% is clamped; VRAM above total×2 marks the read failed.
- **Tests:**
  1. Pure `node_use(prev, cur, elapsed_100ns)`: (0, 5_000_000, 10_000_000) gives 5000; backwards gives 0.
  2. Ignored (hardware): at least one adapter on this PC, total VRAM of the RTX 5080 between 15 and 17 GiB.
  3. Live: 200 `refresh()` calls leave the handle count unchanged (±2).
  4. Live, ignored (admin): time one full per-process round over all processes; print it; must be under 25 ms.
- **Proof:** `cargo test --lib sample::gpu` passes; the ignored test passes from an admin prompt.
- **Commit:** `feat: add gpu and vram probes`

### T7. Kernel trace for network bytes
- **Files:** `src/etw.rs`. **Consumes:** nothing.
- **Steps:**
  1. Session name `TaskControl-Kernel`, own fixed GUID, `LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE`, `EnableFlags = EVENT_TRACE_FLAG_NETWORK_TCPIP`, `Wnode.ClientContext = 1`, `Wnode.Flags = WNODE_FLAG_TRACED_GUID`, 64 KB buffers, 2 to 8 of them, flush timer 1 s. The properties buffer is `EVENT_TRACE_PROPERTIES` followed by the name; `LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>()`.
  2. `stop_orphan()`: `ControlTraceW(default, name, props, EVENT_TRACE_CONTROL_STOP)`; `ERROR_WMI_INSTANCE_NOT_FOUND` (4201) is success. `start()` always calls it first. If `StartTraceW` still returns `ERROR_ALREADY_EXISTS`, stop and retry once. `ERROR_NO_SYSTEM_RESOURCES` (1450) means all system logger slots are taken: return `Err`, and the recorder shows Net as unavailable and retries every minute.
  3. Consumer thread: `OpenTraceW` with `PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD`, then `ProcessTrace` (blocks). Callback: provider GUID TcpIp `9A280AC0-C8E0-11D1-84E2-00C04FB998A2` or UdpIp `BF3A50C5-A9C9-4988-A005-2DF0B7C80F80`; opcodes 10 and 26 are sent, 11 and 27 received; `UserData` holds the process ID as u32 at offset 0 and the size as u32 at offset 4 (check `UserDataLength >= 8`). Add into `Mutex<HashMap<u32, (u64, u64)>>`.
  4. `drain()` swaps the map out. `stop()` stops the session, which ends `ProcessTrace`, then `CloseTrace` and join.
  5. Phase 1 does not enable process start and stop events; see question Q7.
- **Tests (ignored, admin):**
  1. `start()`, then `start()` of a second `NetTrace` in the same test without stopping the first: the second succeeds (orphan path) and the first consumer thread ends.
  2. Start, send 1 MiB over a loopback TCP pair inside the test, wait 2 s, `drain()`: print the bytes for this process ID. Pass if at least 1 MiB in each direction; if loopback is not reported (not confirmed), the test prints `LOOPBACK NOT TRACED` and the manual comparison in T22 covers it.
  3. After `stop()`, `logman query -ets` does not list `TaskControl-Kernel`.
- **Proof:** `cargo test --lib etw -- --ignored` from an admin prompt passes.
- **Commit:** `feat: add kernel trace for per-process network bytes`

### T8. Apps: registry, names, publishers, type, icons
- **Files:** `src/apps.rs`. **Consumes:** T1.
- **How the Monitor list gets publisher names:** from the file's version information, `CompanyName`, read with `GetFileVersionInfoW` and `VerQueryValueW` (first entry of `\VarFileInfo\Translation`). The app name is `FileDescription`, falling back to the file name without extension. This is done once per path on the writer thread, stored in the `app` table with file size and modified time, and read again only when either changes. No signature is checked in phase 1, so no row is labelled signed or unsigned and nothing depends on the name being true. Phase 2 replaces the stored publisher with the verified signer.
- **Steps:**
  1. `Registry` (behind a mutex in `Shared`): `intern(path)` returns the existing ID or the next free one and queues `WriterMsg::NewApp`. IDs are loaded from the `app` table at start. Paths compare without case.
  2. A process whose path cannot be read (System, Registry, Memory Compression, protected processes) uses its image name as the path.
  3. `kind(path, has_window)`: under `%SystemRoot%` or a pseudo path gives `Windows`; has a visible, unowned, titled top-level window gives `App`; else `Background`. `windows_pids()` uses `EnumWindows` and is called only while the window is open.
  4. `icon_bgra(path, px)`: `SHDefExtractIconW` at `px`, `GetIconInfo`, `GetDIBits` to premultiplied BGRA, then `DestroyIcon` and `DeleteObject` on both bitmaps. Called only by the open window, for visible rows, at most 4 per frame.
- **Tests:**
  1. `resolve_info(r"C:\Windows\System32\cmd.exe")` gives publisher `Microsoft Corporation` and a non-empty name.
  2. `resolve_info` on a temp file with no version data gives the file stem and an empty publisher.
  3. `intern("C:\\A\\b.exe")` and `intern("c:\\a\\B.EXE")` return the same ID; a new path returns the previous maximum plus 1.
  4. `kind`: `C:\Windows\explorer.exe` with a window is `Windows`; `C:\Program Files\x\y.exe` with a window is `App`, without is `Background`.
  5. `icon_bgra(cmd.exe, 20)` returns 1600 bytes; 500 calls leave GDI object count unchanged (±2, via `GetGuiResources`).
- **Proof:** `cargo test --lib apps` shows 5 passed.
- **Commit:** `feat: add app registry, names, publishers and icons`

### T9. Recorder: sampler loop, live ring, writer thread
- **Files:** `src/sample/mod.rs`, `src/recorder.rs`, `src/app.rs` (the `--headless`, `--dbinfo`, `--data` paths). **Consumes:** T2 to T8.
- **Types:**
```rust
pub struct Live { pub ring: VecDeque<Row>,            // last 330 S1 rows, same packed form as the database
                  pub now: Vec<Entry>, pub sys_now: SysVals, pub details: Details, pub procs: HashMap<ProcKey, u32 /*app id*/> }
pub struct Shared { pub live: Mutex<Live>, pub apps: Mutex<Registry>, pub notices: Mutex<Vec<Notice>>,
                    pub ui_hwnd: AtomicIsize, pub recording: AtomicBool }
pub enum WriterMsg { NewApp { id: u32, path: String }, Row(Row), Query(Query, u64 /*request id*/), Setting(String, String), Flush, Stop }
pub enum Notice { DbRecovered(PathBuf), DbTooNew(u32), DiskLow, DiskOk, SourceOff(&'static str), HotkeyTaken }
pub enum TickTime { Normal(i64), Back(i64) }
```
- **Steps:**
  1. Sampler loop, once per second on a monotonic schedule (waitable timer). Each tick: wall time, snapshot, system probes, disks, GPU totals, `NetTrace::drain`.
     Disk and GPU reads run on a separate probe thread, so a stuck driver or drive cannot stall recording. It publishes
     its latest result with a time; the sampler uses it if it is under 2 s old, and otherwise records unknown.
     Process handles are shared with it as `Arc`, so none is closed while in use.
  2. Process handles: for each new `ProcKey`, `OpenProcess(PROCESS_QUERY_INFORMATION)` and on failure `PROCESS_QUERY_LIMITED_INFORMATION`; confirm `GetProcessTimes` creation time equals `key.start`, otherwise close it (the ID was reused); read the path once; keep the handle for GPU queries; close it when the key leaves the snapshot.
  3. `tick_time(wall, last_t)`: `t = round(wall)`; `t == last_t` gives `Normal(last_t+1)`; `t == last_t-1` gives `Normal(last_t+1)`; `t <= last_t-2` gives `Back(t)`.
  4. Baseline reset (no row is written for that tick, all previous counters are replaced, next row is full) when: first tick; `SamplerCmd::Resume`; `SamplerCmd::ClockChanged`; monotonic gap since the last tick above 3 s; `|wall delta − monotonic delta|` above 2 s; `TickTime::Back`.
  5. Group process deltas by app ID, add network bytes by process ID (looked up in the current map, then the previous one; otherwise app `<unknown>`), build `cur: Vec<Entry>`, call `sparse` with `full` when `t % 60 == 0` or after a reset, pack, push to the ring and send `WriterMsg::Row`. Then `PostMessageW(ui_hwnd, WM_TICK)`.
  6. Writer thread owns the only connection. It buffers rows and commits every 10 s; after each commit checks free space with `GetDiskFreeSpaceExW` and `disk_ok`; calls `roll_and_prune` once a minute; resolves at most 5 pending app names per cycle; answers `Query` and posts `WM_QUERY_DONE`.
  7. Low disk or `SQLITE_FULL`: set `recording=false`, push `Notice::DiskLow`, drop rows instead of buffering them; the live ring keeps working. Back above 1.1 GiB: resume and push `DiskOk`.
  8. Corruption error at run time (`Db::is_corruption`): close, call `open` again (which renames and recreates), re-insert every registry app, push `DbRecovered`.
  9. `TooNew`: no writing at all, `Notice::DbTooNew`, live view only.
  10. Stop order: sampler, trace, then writer `Stop` (commit, `close_clean`).
  11. Crash record: a panic hook appends time, version, thread, message and location to `crash.log` in the data folder
      (kept under 256 KB). Nothing is sent. Restarting after a crash comes with the scheduled task in phase 5.
  12. `--headless` runs the three threads until Ctrl+C. `--dbinfo` opens the database read-only and prints size, row counts and first/last `t` per level, app count, and `quick_check`.
- **Tests:**
  1. `tick_time`: (100.4, 99) Normal(100); (100.4, 100) Normal(101); (98.0, 100) Back(98).
  2. Pure `needs_reset(mono_gap, wall_delta)`: (1.0, 1.0) false; (3.5, 3.5) true; (1.0, 3600.0) true; (1.0, −30.0) true.
  3. Writer with a temp folder: send 25 rows, `Flush`, `Stop`: database has 25 S1 rows and `meta.clean == 1`.
  4. Writer low disk: inject `free = 500 MB` through a test hook function pointer: rows are not written and one `DiskLow` notice exists; raise to 2 GiB: writing resumes and one `DiskOk` exists.
  5. Writer corruption: overwrite the open file's first page through a second handle, send rows until an error path triggers, or call the recovery function directly: a `history.damaged-*` file exists and the new database holds the registry's apps.
  6. Ignored (admin): `--headless --data <temp>` for 130 s, then `--dbinfo`: S1 rows between 120 and 131, M1 rows at least 1, `quick_check` ok.
- **Proof:** `cargo test --lib recorder sample::tests` passes; test 6 passes from an admin prompt.
- **Commit:** `feat: add recorder loop, live ring and writer thread`

### T10. Single copy, show event, elevation
- **Files:** `src/single.rs`. **Consumes:** nothing.
- **Steps:**
  1. Not elevated (`TokenElevation`): `OpenEventW(EVENT_MODIFY_STATE, false, "Local\\TaskControl.Show")`. Success: `SetEvent`, return `Signalled` (exit 0, no admin prompt). Failure: `ShellExecuteW` with verb `runas` on our own path, return `Relaunched`.
  2. Elevated: open `C:\ProgramData\Task Control\lock` with share mode 0. The data folder is created with a security descriptor allowing only Administrators and SYSTEM (`O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)`), so a normal program cannot hold this file. If the folder already exists, check that it is a real folder and not a link, that Administrators or SYSTEM own it, and that nobody else can write to it. If not, do not use it: any program may create folders in ProgramData, and an elevated process must not write into one it does not control. Run without recording: `Guard::data_dir()` returns `None`, `Shared.data_dir` is `None`, and the program pushes `Notice::FolderRefused(path)`. The show event alone then decides whether a copy is running. If the open fails with a sharing violation, a real copy is running: open the event, `SetEvent`, return `Signalled`.
  3. Otherwise create the event with `CreateEventW(Some(&sa), false /*auto reset*/, false, name)`, where `sa` comes from `ConvertStringSecurityDescriptorToSecurityDescriptorW("D:(A;;GA;;;BA)(A;;GA;;;SY)(A;;0x0002;;;AU)S:(ML;;NW;;;ME)", SDDL_REVISION_1, ..)`. `0x0002` is `EVENT_MODIFY_STATE` and nothing else, so signed-in users can set the event and cannot wait on, reset, or change it. The `ML` entry labels it medium integrity so a normal-privilege copy may write to an object owned by the elevated one. `LocalFree` the descriptor.
  4. If the event already existed (`ERROR_ALREADY_EXISTS`) although we hold the lock, another program created the name first. Use the handle anyway and log it: the event carries no data, so the worst outcome is that someone else can show our window.
  5. `enable_debug_privilege()`: `OpenProcessToken`, `LookupPrivilegeValueW(SE_DEBUG_NAME)`, `AdjustTokenPrivileges`.
- **Tests:**
  1. The SDDL string converts without error (runs unelevated).
  2. Ignored (admin): `start()` returns `Run`; a second `start()` in a child process started unelevated returns `Signalled` and the first one's event becomes signalled within 1 s.
  3. Ignored (admin): a folder created with inherited permissions, and one that is a junction, are both refused.
  4. Ignored (admin): from an unelevated child, `OpenEventW` with `SYNCHRONIZE` fails with access denied.
- **Proof:** `cargo test --lib single` passes; ignored tests pass from an admin prompt.
- **Commit:** `feat: add single-copy guard, show event and elevation`

### T11. Assets, theme, text formats, icon parser
- **Files:** `assets/icons/*.xml`, `assets/fonts/*`, `src/ui/theme.rs`, `src/ui/fmt.rs`, `src/ui/icons.rs`.
- **Steps:**
  1. Fetch each icon from `https://raw.githubusercontent.com/godwin159/icons-d2/8ba284df886bd286383b3ab928fa988fc81ae3f1/packages/android/src/main/res/drawable/solar_<name>_linear.xml` into `assets/icons/<name>.xml`. Phase 1 list (all confirmed present in `names.txt` and fetched with HTTP 200): `cpu` (CPU), `server_minimalistic` (Memory), `ssd_round` (Disk), `monitor` (GPU), `global` (Net), `widget_2` (Processes), `pulse` (Monitor navigation item and logo mark), `settings`, `magnifier`, `sort_vertical`, `alt_arrow_down`, `double_alt_arrow_right`, `pin`, `plug_circle` (no data), `play` (running), `close_circle` (clear search), `info_circle`, `history`, `calendar`, `sun`, `moon`, `minimize`, `maximize`, `close`, `quit_full_screen_square`, `pause`.
  2. Fonts: Roboto static files for weights 400, 500 and 700, about 124 KB each, with their license text. See question Q11 for the source.
  3. `icons::parse`: read every `<path>`; attributes `pathData`, `strokeColor`, `strokeWidth`, `fillColor`, `fillType`; viewport from `<vector>`. Commands supported, absolute and relative: `M L H V C S Q T Z`, with implicit repeats. `A` (arc) is supported by passing it to Direct2D's own arc segment. Any other letter, or a `<group>`, `<clip-path>` or gradient element, returns `Err(IconError::Unsupported{what})`. Colors in the file are ignored: stroke paths are stroked and fill paths are filled with the theme color; `fillType="evenOdd"` sets the alternate fill mode; a path with both is filled then stroked. Stroke caps and joins are round, as in every file checked.
  4. What the 40 fetched files actually contain: only `M L H V C Z`, all absolute, all stroke-only, width 1.5, round caps and joins, viewport 24. So the extra commands and the fill path are guards, exercised by tests rather than by today's icons.
  5. `theme.rs`: the two color columns from `ui-notes.md` as constants, with the accent replaced by ours: teal `#0B7A7C` with white text; alternatives purple, blue, green, orange, pink. Each theme stores its own accent (`settings` keys `accent_light`, `accent_dark`, `theme`).
- **Tests:**
  1. Every file in `ICONS` parses (`include_str!` list); failure names the icon.
  2. `M4.6 12H2.75` gives `[Move(4.6,12), Line(2.75,12)]`.
  3. `m1 1l2 0 0 2z` gives Move(1,1), Line(3,1), Line(3,3), Close.
  4. A path with `fillColor` and no `strokeColor` gives `fill == true`, `stroke == None`.
  5. `<group>` returns `Unsupported`.
  6. `fmt`: `pct(1234)` is `12.3%`; `pct(10000)` is `100%`; `bytes(1536*1024)` is `1.5 MB`; `rate(0)` is `0 B/s`; `parse_local("2026-12-26 14:30")` round-trips through `axis_time`.
- **Proof:** `cargo test --lib ui::icons ui::fmt ui::theme` passes.
- **Commit:** `feat: add icons, fonts, theme colors and text formatting`

### T12. Drawing layer
- **Files:** `src/ui/gfx.rs`. **Consumes:** T11.
- **Steps:**
  1. `Gfx::new`: `D2D1CreateFactory` single-threaded, `CreateHwndRenderTarget` with `D2D1_RENDER_TARGET_TYPE_SOFTWARE` and `D2D1_PRESENT_OPTIONS_IMMEDIATELY` as in the spike, `SetDpi(dpi, dpi)`.
  2. Fonts: `IDWriteFactory5::CreateInMemoryFontFileLoader`, `RegisterFontFileLoader`, `CreateInMemoryFontFileReference` over the `include_bytes!` data with a non-null owner object so DirectWrite does not copy it, a font set builder, `CreateFontCollectionFromFontSet`, then text formats for 12, 13 and 14 px in weights 400, 500, 700. `Drop` unregisters the loader.
  3. Icons: build one `ID2D1PathGeometry` per (icon, pixel size) with the scale baked into the coordinates (no transform matrix needed), cached in a map. Round stroke style created once.
  4. Brush cache by color; gradient brush helper for the graph fill.
  5. `end()` returns true on `D2DERR_RECREATE_TARGET`; the caller drops and rebuilds `Gfx`.
  6. `Gfx` owns every graphics object. Dropping it frees them all; nothing graphics-related lives outside it.
- **Tests:** ignored visual test `gfx_smoke`: opens a 400×300 window, draws text in three weights, every icon in a grid, a rounded rectangle and a gradient, holds for 2 s, closes. Asserts all calls returned `Ok` and GDI object count returns to its starting value (±2) after drop.
- **Proof:** `cargo test --lib ui::gfx -- --ignored` passes and the grid looks right (one screenshot checked by eye).
- **Commit:** `feat: add direct2d drawing layer with embedded font and icons`

### T13. Controller window: tray, hotkey, system messages
- **Files:** `src/ui/mod.rs`, `src/app.rs` (default run path). **Consumes:** T9, T10.
- **Steps:**
  1. `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` first.
  2. A hidden top-level window (not message-only, so it receives broadcasts). Message loop: `MsgWaitForMultipleObjectsEx` on the show event plus messages.
  3. Tray: `Shell_NotifyIconW(NIM_ADD)` then `NIM_SETVERSION` (version 4), identified by `uID`. The icon is built at run time: the `pulse` icon in white on an accent rounded square, drawn into a 32-bit bitmap and turned into an icon with `CreateIconIndirect` (no resource file). Left click toggles the window; right click shows Open and Exit.
  4. Explorer restart: `RegisterWindowMessageW("TaskbarCreated")`, and `ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None)` because Explorer runs at normal privilege and its broadcast is otherwise blocked from reaching an elevated window. On receipt, add the tray icon again.
  5. Hotkey: `RegisterHotKey(hwnd, 1, MOD_WIN | MOD_CONTROL | MOD_NOREPEAT, 'A')`. On failure push `Notice::HotkeyTaken`; do not exit.
  6. Sleep and wake: `RegisterSuspendResumeNotification(hwnd, DEVICE_NOTIFY_WINDOW_HANDLE)`. `PBT_APMSUSPEND` sends `SamplerCmd::Suspend` and `WriterMsg::Flush`. `PBT_APMRESUMEAUTOMATIC` sends `Resume`. The sampler's 3 s gap rule is the backstop if a message is missed.
  7. Clock: `WM_TIMECHANGE` sends `SamplerCmd::ClockChanged`.
  8. `WM_QUERYENDSESSION` returns true; `WM_ENDSESSION` and Exit run the stop order from T9 and remove the tray icon.
  9. Show event or hotkey: open the window if absent, else bring it forward. `WM_TICK`: if the window exists, mark it for redraw. Notices are shown as a tray balloon once each.
- **Tests (manual checklist, run from an admin prompt, each with the expected result):**
  1. Start: tray icon appears, no window. Private working set under 15 MB after 30 s.
  2. Start a second copy from a normal prompt: no admin prompt, window appears (window is T14; until then the log line `show requested` appears).
  3. `taskkill /f /im explorer.exe` then `start explorer`: tray icon is back within 5 s.
  4. Win+Ctrl+A toggles.
  5. Kill the program with `taskkill /f`, start it again: it starts, `logman query -ets` shows exactly one `TaskControl-Kernel`.
  6. Sleep the PC for 1 minute: after wake, `--dbinfo` shows no S1 rows inside the sleep period and rows resuming within 3 s of wake.
  7. Set the clock back 2 minutes, wait 30 s, restore: program keeps running; `quick_check` ok.
- **Proof:** all seven observed.
- **Commit:** `feat: add tray, hotkey and system change handling`

### T14. Main window, widgets, input
- **Files:** `src/ui/window.rs`, `src/ui/widgets.rs`. **Consumes:** T12, T13.
- **Steps:**
  1. Window 853×959 DIPs by default, resizable, minimum 640×600. Custom title bar: `WM_NCCALCSIZE` removes the standard frame, `DWMWA_WINDOW_CORNER_PREFERENCE` rounds corners, `WM_NCHITTEST` returns caption, resize borders and `HTMAXBUTTON` over the maximize button so snap layouts work. Buttons: cog, minimize, maximize, close.
  2. All per-window state is one `Box<Window>` in `GWLP_USERDATA`: `Gfx`, widget list, `Monitor`, icon bitmap cache, timers. `WM_CLOSE` destroys the window. `WM_NCDESTROY` calls `uia::disconnect`, kills timers, takes the box and drops it. After that the process holds no graphics objects. The window class stays registered (once).
  3. Scaling: `WM_DPICHANGED` applies the suggested rectangle, `SetDpi`, clears the icon and geometry caches. `WM_SIZE` calls `Resize`. `WM_DISPLAYCHANGE` and a `true` from `Gfx::end` rebuild `Gfx`. `--dpi <n>` forces a scale for screenshots.
  4. Redraw only on input, `WM_TICK`, or `WM_QUERY_DONE`. No animation timer.
  5. `widgets.rs`: each frame builds `Vec<Widget>`; the same list serves mouse hit testing, keyboard focus order and the screen reader tree. Tab and Shift+Tab move focus; Enter and Space activate; arrows move within tabs, menus and the list; Esc closes a menu, then unpins; Ctrl+F focuses search. Focus is drawn as a 2 px accent outline.
  6. `Menu`: custom-drawn popup list inside the window, used by the cog, time and sort menus. `TextBox`: caret, typing, Backspace, Delete, Home, End, Ctrl+A, Ctrl+V (`shortcut: no text selection by mouse and no IME composition window, upgrade if non-Latin search is needed`).
  7. Bottom navigation with one item, Monitor, in its active pill. Window position and size saved in settings on close.
  8. Cog menu: Theme (Light, Dark, System), Accent (six), "History: N MB" (read-only), About, Exit. About is a card listing the version, "Icons: Solar by 480 Design, CC BY 4.0", the Roboto license, and SQLite.
  9. System theme follows `AppsUseLightTheme` and redraws on `WM_SETTINGCHANGE`.
- **Tests:**
  1. `Ui::hit`: three widgets, overlapping pair returns the later one; a point outside returns `None`.
  2. `focus_next` wraps from the last to the first and skips disabled widgets; `focus_prev` mirrors it.
  3. `TextBox`: type `abc`, Home, Delete gives `bc`; Ctrl+A then `x` gives `x`.
  4. Pure `hit_test_frame(x, y, w, h, dpi, maximized)`: (2,2) is top-left resize; (400,10) is caption; the maximize button rectangle is `HTMAXBUTTON`; when maximized, no resize zones.
  5. Manual: open and close the window 20 times; private working set and GDI/USER counts after the last close are within 0.5 MB and ±2 of the values after the first close.
- **Proof:** `cargo test --lib ui::widgets ui::window` passes; manual test 5 observed.
- **Commit:** `feat: add main window, widget list and keyboard input`

### T15. Graph
- **Files:** `src/ui/graph.rs`. **Consumes:** T12 for drawing; the pure parts need only T1.
- **Algorithms:**
  - `downsample(pts, n)`: if `pts.len() <= n` return as is. Otherwise split by time into `n` equal buckets; each output has `avg = Σ avg×n / Σ n`, `peak = max peak`, `n = Σ n`, `t` of the first point. Empty buckets give no point.
  - Gaps: two consecutive points more than twice the level step apart are not joined; the gap is drawn as a dotted line with the `plug_circle` icon.
  - `scale`: CPU, GPU, Memory: top is the smallest of 10, 20, 30, 50, 65, 80, 100% at or above the visible peak. Processes, Disk, Net: top is the next 1-2-5 step above the peak. Disk and Net use two linear halves when top is more than 4 times the 95th percentile: the lower half ends at the 1-2-5 step above that percentile, shown as the dotted middle line.
  - Drawing: filled stepped area for the average with rounded steps and a vertical gradient; a thin line for the peak when points were merged; color shifts to red above 80% of a fixed-range measure. Top and bottom labels at the right. Memory and GPU show a used/total bar under the graph.
- **Tests:**
  1. `downsample`: 10 points with avg 1..10, n=1, peak equal to avg except point 4 with peak 99; to 5 buckets: 5 points, second bucket `peak == 99`, first bucket `avg == 1.5` (kept as fixed point), every `n == 2`.
  2. 3 points to 5 buckets returns the 3 points unchanged.
  3. A time range with no points in buckets 2 and 3 returns no points for them.
  4. `scale` for CPU with peak 6200 gives top 6500; peak 100 gives 1000.
  5. `scale` for Net with 99 points at 60 KB/s and one at 19 MB/s gives middle 100 KB/s and top 20 MB/s, `y(100 KB/s)` at half height, `y(20 MB/s)` at the top.
  6. `scale` for Net with all points equal gives a single linear range.
- **Proof:** `cargo test --lib ui::graph` shows 6 passed.
- **Commit:** `feat: add graph downsampling, scale and drawing`

### T16. Monitor screen: tabs, live graph, details line
- **Files:** `src/ui/monitor.rs`; adds stub `draw`/`on_event` in `src/ui/timebar.rs` and `src/ui/list.rs` so T17 and T18 only edit their own file. **Consumes:** T9, T14, T15.
- **Steps:**
  1. Layout in DIPs from `ui-notes.md`: tabs y 62–90, graph 105–405, time labels 424, time controls 447–480, search and sort 513, list below; everything stretches horizontally.
  2. Tabs CPU, Memory, Disk, GPU, Net, Processes, each a pill with bold name and live value. A tab whose source is off is hidden. No `+` button in phase 1.
  3. Graph values per tab: CPU `cpu`; Memory `mem` over `mem_total`; Disk `disk_r + disk_w` as a rate; GPU `gpu` with the VRAM bar; Net `net_rx + net_tx` as a rate; Processes `procs`.
  4. Device selector on Disk and GPU when more than one device: "All" plus each device name; a selected device reads its values from the `dev` list.
  5. Live range (5 minutes) is drawn from `Live.ring` with no database query.
  6. Details line under the graph. CPU: processes, threads, handles, uptime, speed if `CallNtPowerInformation` answers. Memory: in use, committed, hardware reserved; cached if T5's call works. Disk: read rate, write rate, active time, response time. GPU: adapter name, VRAM used/total, driver version.
  7. Per-core view: a small button on the CPU tab switches the graph to one mini graph per logical processor. It is live
     only and not stored.
  8. Banner row above the tabs for standing notices: disk nearly full, database replaced (with the kept file's name), database too new, a source unavailable.
- **Tests:**
  1. Pure `layout(w, h)` at 853×959 returns the rectangles above; at 1920×1040 the graph width is `w − 2×margin` and row height stays 40.
  2. Pure `tab_value(Measure, &SysVals)`: `None` for a `None` source (tab hidden), `"12.3%"` for cpu 1234.
  3. Manual: CPU tab value within 5 points of Task Manager's CPU while running a single-thread busy loop; memory within 0.3 GB; process count within 3.
- **Proof:** `cargo test --lib ui::monitor` passes; manual check 3 observed.
- **Commit:** `feat: add monitor screen with tabs, live graph and details`

### T17. History navigation
- **Files:** `src/ui/timebar.rs`. **Consumes:** T16, T3.
- **Steps:**
  1. Period button and menu: 5 minutes, 3 hours, 1 day, 3 days, 30 days, 1 year, All time, Custom. Custom opens two text boxes in `YYYY-MM-DD HH:MM` local time, validated with `fmt::parse_local`.
  2. A range change sends `WriterMsg::Query` with `pick_level` and the graph width in buckets; the reply arrives by `WM_QUERY_DONE`. Replies carry a request number; stale ones are dropped. All time uses `bounds()`.
  3. Range slider with a mini graph of the whole chosen period and a draggable framed window. Dragging on the main graph zooms; the period button then reads "Zoom Out".
  4. Hover: vertical line and an inverted tooltip with date, time, total, and the top 5 apps from a `moment` query (debounced 80 ms; from the ring when live), then "Click graph to see N others".
  5. Click pins the moment (line with end dots); the list shows that moment; a "Return to live" button appears. Esc unpins.
  6. Times are stored in UTC and shown in local time.
- **Tests:**
  1. Pure `period_range(Period::Hours3, now)` gives `(now−10800, now)`; `AllTime` with bounds (100, 900) gives (100, 900); with no data gives the 5-minute live range.
  2. Pure `zoom(range, x0, x1, width)`: range (0, 1000), x 100..300 of width 1000 gives (100, 300); a drag under 4 px is a click, not a zoom.
  3. Pure `slider_to_range` and back round-trip within 1 s.
  4. Stale reply: request 7 pending, reply 6 arrives: view unchanged.
  5. Manual: after T9's database has run 10 minutes, 3 hours shows data only in the last 10 minutes with a dotted gap before it; pinning a point 5 minutes back changes the list values.
- **Proof:** `cargo test --lib ui::timebar` passes; manual check 5 observed.
- **Commit:** `feat: add time range, zoom, pin and hover tooltip`

### T18. App list
- **Files:** `src/ui/list.rs`. **Consumes:** T16, T8.
- **Steps:**
  1. 40 px rows grouped under Apps, Background Processes, Windows. Row: icon, name, running triangle (filled when the app is running now), process count, publisher in gray, mini graph of the visible range, value pill for the current tab (darker and bolder with higher values). No menu button and no activity icons in phase 1.
  2. Values come from `Live.now`, or from the pinned moment.
  3. Sort menu: current measure (default, descending), Publisher, App Type. Hint line "Hold Ctrl to pause": while Ctrl is down the order and values do not change.
  4. Search filters by name, publisher or path, without case.
  5. Mini graphs: live range from the ring; other ranges from a `rows` query with `max_rows = 120`.
  6. Only visible rows are drawn and only their icons are loaded. Mouse wheel and Page keys scroll.
- **Tests:**
  1. `sort_rows` by measure: values 5, 50, 20 give 50, 20, 5; ties break by name.
  2. `sort_rows` by Publisher: empty publisher sorts last; by App Type: Apps, Background, Windows.
  3. `filter(rows, "micro")` matches publisher `Microsoft Corporation` and name `MicroCalc`, not `Chrome`.
  4. Pure `visible_rows(scroll, height, count)`: (0, 400, 100) gives 0..10; (60, 400, 100) gives 1..12.
  5. Manual: with Ctrl held for 5 s the order does not change while the graph keeps moving.
- **Proof:** `cargo test --lib ui::list` passes; manual check 5 observed.
- **Commit:** `feat: add app list with search, sort and pause`

### T19. Screen reader support
- **Files:** `src/ui/uia.rs` (plus the one `WM_GETOBJECT` line T14 left as a call to `uia::handle_getobject`). **Consumes:** T14.
- **Steps:**
  1. One `#[implement]` type covering `IRawElementProviderSimple`, `IRawElementProviderFragment`, `IRawElementProviderFragmentRoot` and `IInvokeProvider`, holding the window handle and a widget ID (0 is the root). Read the exact trait method lists from `Win32/UI/Accessibility/mod.rs` (traits at lines 3341, 4315, 4446, 4635) before writing.
  2. Properties come from the current widget list: name, control type from `role` (button, tab item, list item, edit, menu item, text, image for the graph with its current value as the name), bounding rectangle, focus state, enabled state. `Invoke` posts the widget's action to the window.
  3. `WM_GETOBJECT` with `UiaRootObjectId` returns `UiaReturnRawElementProvider`. The UI Automation library is therefore loaded only when a screen reader asks.
  4. `disconnect`: `UiaReturnRawElementProvider(hwnd, 0, 0, None)` and `UiaDisconnectProvider` on window destruction.
  5. A provider whose widget ID no longer exists returns `UIA_E_ELEMENTNOTAVAILABLE`.
- **Tests:**
  1. Pure `role_to_control_type` for each role.
  2. Pure `navigate(ids, current, direction)`: first child, next, previous, parent.
  3. Manual with Narrator: Tab through tabs, search, sort, list; each is announced with name and type; Enter on a tab switches it.
  4. Manual: with no screen reader running, `UIAutomationCore.dll` is not among the loaded modules.
- **Proof:** `cargo test --lib ui::uia` passes; manual checks 3 and 4 observed.
- **Commit:** `feat: expose controls to screen readers`

### T20. Scripts
- **Files:** `tools/budget.ps1`, `tools/soak.ps1`, `tools/shots.ps1`. See section 5.
- **Proof:** `budget.ps1` prints its table and exits 0 or 1; `soak.ps1 -Minutes 3` completes and writes a CSV.
- **Commit:** `chore: add budget, soak and screenshot scripts`

### T21. Phase gate
- **Steps:**
  1. `cargo test --lib` and, elevated, `cargo test --lib -- --ignored`: 0 failed.
  2. `tools\budget.ps1`: exit 0.
  3. `tools\soak.ps1 -Minutes 60`: exit 0.
  4. `tools\shots.ps1`: Monitor in light and dark at 100% and 150% (four images under `target\shots`), checked against `docs/ui-reference`.
  5. Comparison against Task Manager for CPU, memory, disk, GPU, VRAM and network, values noted.
  6. Storage: from the soak's `--dbinfo` output, compute bytes per hour for S1 and M1 and replace the spec's 180 MB and 215 MB per year estimates with the measured projection (spec section 6 asks for this).
  7. Any missed budget is fixed before the phase is called done.
- **Commit:** `docs: record phase 1 measurements` (only the spec's numbers change)

## 4. What can run in parallel

| Wave | Tasks | Why they do not collide |
|---|---|---|
| 1 | T0 | Creates every file |
| 2 | T1, T7, T10, T11 | Separate files, no shared types beyond T0's stubs |
| 3 | T2, T4, T5, T6, T8, T12, T15 (pure parts) | Each owns its file; all need only T1 or T11 |
| 4 | T3, then T9 | T9 needs T2 to T8 |
| 5 | T13, then T14 | `ui/mod.rs`, then `window.rs` and `widgets.rs` |
| 6 | T16 | Creates the stubs for the next wave |
| 7 | T17, T18, T19, T20 | `timebar.rs`, `list.rs`, `uia.rs`, `tools/` |
| 8 | T21 | |

## 5. Scripts

**`tools/budget.ps1`** (about 65 s; `#Requires -RunAsAdministrator`; expects the program already running in the tray):
1. Find the process. For 20 s sample once a second: private working set (`Get-Counter "\Process V2(taskcontrol:<pid>)\Working Set - Private"`), private bytes, and CPU as Δ`TotalProcessorTime` / (elapsed × logical processors).
2. Start `taskcontrol.exe` again to raise the show event; wait 5 s; sample 20 s with the window open.
3. `CloseMainWindow()`; wait 5 s; sample 10 s.
4. Print a table and exit 1 unless: tray median under 15 MB; window median under 40 MB; after-close median under 15 MB; CPU under 0.5% in every stage; `target\release\taskcontrol.exe` under 5 MB.

**`tools/soak.ps1 -Minutes 60`** (`#Requires -RunAsAdministrator`):
1. Every 30 s append to `target\soak-<timestamp>.csv`: time, window state, private working set, private bytes, handles, threads, GDI and USER objects (`GetGuiResources` through `Add-Type`), and the system process count.
2. Every 2 minutes toggle the window (show event to open, `CloseMainWindow()` to close), so half the samples are in each state.
3. At the end run `taskcontrol.exe --dbinfo` and append its output.
4. Exit 1 unless, comparing window-closed samples of minutes 10–20 with minutes 50–60: private bytes median grows under 1 MB; `handles − process count` median grows under 20 (we hold one handle per process, so raw handles follow the process count); threads equal; GDI and USER within ±2; `quick_check` is ok; S1 row count is at least 95% of the seconds elapsed.

**`tools/shots.ps1`**: starts `taskcontrol.exe --dpi 96` and `--dpi 144`, switches theme through the settings key, captures the window rectangle with `CopyFromScreen` into `target\shots\monitor-{light,dark}-{100,150}.png`.

## 6. Where each required case is handled

| Case | Task | Rule |
|---|---|---|
| Process identity | T4, T9 | `ProcKey { pid, start }`; a handle is kept only if its creation time matches |
| Process starts | T4 | Started inside the interval: whole counter counts. Seen first otherwise: baseline, 0 |
| Process exits | T4, T2 | Last partial interval not counted; state and handle dropped; exit marker written once |
| Counter goes backwards | T4 | Delta 0, new baseline |
| Orphaned trace session | T7 | Stop by name before every start |
| Sleep and wake | T13, T9 | Suspend/resume messages plus the 3 s gap rule; no rows for the gap; next row full |
| Clock changes | T9, T3 | Wall versus monotonic check; overwrite row by row; rollup marks lowered; never a bulk delete |
| Rollup before deletion | T3 | Two transactions; the delete limit is read from committed marks |
| Damaged database | T3, T9 | Renamed and kept, new file, banner and tray notice |
| Low disk | T9 | Under 1 GiB stop writing, notice; resume at 1.1 GiB |
| Explorer restart | T13 | `TaskbarCreated` allowed through the message filter; icon added again |
| Scaling changes | T14 | `WM_DPICHANGED`, caches cleared; layout in DIPs |
| Resources freed on close | T14, T12 | One boxed `Window`, dropped in `WM_NCDESTROY`; checked by budget and soak |
| Show event | T10 | `Local\TaskControl.Show`, set-only for signed-in users, medium label, lock file as the real single-copy guard |

## 7. Spec problems and recommended answers

| # | Issue | Recommendation |
|---|---|---|
| Q1 | Section 6 says one row holds the system values plus a packed app list; section 18 says packed rows carry a version and field mask. It does not say whether system values are packed too. | System values as nullable SQL columns (graphs aggregate in SQL, NULL means unknown, later phases add columns without rewriting). Only the app and device lists are packed. |
| Q2 | "Disk and GPU tabs total all devices, with a selector" needs per-device history, which the storage section does not mention. | Add the `dev` packed column and `device` table now, since storage is the costly thing to change later. |
| Q3 | "Total" of GPU use across adapters, and of disk active time across disks, is not a meaningful sum. | GPU total is the busiest adapter; VRAM is summed. The Disk graph plots read plus write bytes per second (summable, and matches the per-app values); active time is stored as the busiest disk for phase 3's slowdown rule. |
| Q4 | How CPU use is calculated. | Time-based, across all logical processors. Windows 11's Task Manager has used the same method since its May 2025 update, so the values should agree closely. |
| Q5 | Memory "cached" needs an undocumented information class (80). | Its layout is confirmed in System Informer's headers. Used in T5, hidden if it fails. |
| Q6 | The per-core view and the hardware details line have no phase. | Both in phase 1 (T5, T16). The per-core view is live only. |
| Q7 | Module table says the trace also gives process starts and stops. Phase 1 has no use for them. | Enable only network events now; add process events in phase 3 with the events that need them. |
| Q8 | Per-app network is traced; system total could be the sum of apps or the adapter counters. | Adapter counters for the total (matches Task Manager); per-app values from the trace. The two will not add up exactly. |
| Q9 | "Starting it again only signals the running copy" conflicts with a start that always asks for admin. | No manifest. The copy checks the event first, and only asks for elevation when no copy answers. |
| Q10 | The named event can be created first by another program. | Accepted: it carries no data. The admin-only lock file decides whether a copy is running. |
| Q11 | "Roboto, embedded": no font file or license is in the project. | Take the three static files and the license from Google's `googlefonts/roboto-3-classic` release v3.016 (OFL-1.1, a 29 MB zip). Needs the user's yes, since it is a download. |
| Q12 | "The app logo is our own": none exists. | Placeholder drawn in code (pulse icon on an accent square) until a logo is supplied. The exe has no file icon until phase 5 adds resources. |
| Q13 | Settings is a side panel in the spec; phase 1 has themes but no side panel. | Cog menu with theme, accent, history size, About, Exit. About carries the CC BY credit, which the license requires as soon as icons ship. |
| Q14 | Sort by CPU priority (section 7) depends on phase 2 rules. Row menu actions are phase 2. Event badges are phase 3. Temperature strip is phase 4. | All left out; nothing shown that does not work. |
| Q15 | "Custom" time range has no described control. | Two typed date-time boxes. |
| Q16 | "Database backed up before it is changed" has nothing to back up at version 1. | The version check and refusal of newer files are in phase 1; the backup copy is written with the first migration. |
| Q17 | Checking a damaged database at every start would read the whole file (hundreds of MB). | Check only after an unclean stop, plus the run-time corruption path. |
| Q18 | 1 second level, "active" has no threshold. | Any non-zero value in 0.01% units or bytes. The soak's size measurement decides whether to raise it. |
| Q19 | An app's average inside a bucket when it ran for part of it. | Averaged over the whole recorded bucket, so half a minute at 10% is 5%. Peak keeps the true maximum. |
| Q20 | Win+Ctrl+A may already be taken on some systems. Not confirmed either way. | Registration failure gives a notice; the tray and second-start paths still work. |
| Q21 | Mini graphs for long ranges would decode every row. | Sample 120 rows (marked shortcut in T3). |
| Q22 | "Readable and writable by administrators only" for the data folder, in a phase with no installer. | T10 creates the folder with that restriction and refuses a folder it does not control. |
| Q23 | Per-process I/O counters include network and device traffic, so they are not disk use. | T4 uses the disk-only counters that Windows gives to administrators. |

**Windows facts checked in the crate source:** signatures of `NtQuerySystemInformation`, `D3DKMT*`, `StartTraceW`, `ControlTraceW`, `OpenTraceW`, `ProcessTrace`, `CreateEventW`, `OpenEventW`, `ConvertStringSecurityDescriptorToSecurityDescriptorW`, `Shell_NotifyIconW`, `RegisterHotKey`, `ChangeWindowMessageFilterEx`, `RegisterSuspendResumeNotification`, `GetDiskFreeSpaceExW`, `GetIfTable2`, `DeviceIoControl`, `GetFileVersionInfoW`, `CreateInMemoryFontFileLoader`, `UiaReturnRawElementProvider`; constants `EVENT_TRACE_SYSTEM_LOGGER_MODE`, `EVENT_TRACE_FLAG_NETWORK_TCPIP`, `EVENT_MODIFY_STATE` (2), `ERROR_WMI_INSTANCE_NOT_FOUND`, `D2DERR_RECREATE_TARGET`, `KMTQAITYPE_*`, `IOCTL_DISK_PERFORMANCE`; struct fields of `DISK_PERFORMANCE`, the D3DKMT segment and node results, `EVENT_HEADER`, `PERFORMANCE_INFORMATION`; the `#[implement]` macro is on by default; the crate's `SYSTEM_PROCESS_INFORMATION` hides start time, CPU times and I/O counters.

**Confirmed in System Informer's source:** the hidden process fields, classes 80 and 148, the TcpIp and UdpIp provider
GUIDs, and that a private kernel trace session name works.

**Not confirmed; each has a test or fallback in its task:**
- Whether loopback traffic is reported by the network trace (T7 test 2).
- Whether `PROCESS_QUERY_LIMITED_INFORMATION` is enough for per-process GPU queries (T9 tries the fuller right first).
- The software-adapter bit in `D3DKMT_ADAPTERTYPE` (T6: if unsure, skip adapters with zero nodes).
- Whether closing the disk handle turns the counters off (T5 keeps handles open either way).
- Whether the unelevated copy can signal the elevated one (T10 test 2).

**Order of risk:** T4 and T7 rest on undocumented layouts, so their live tests run before anything is built on them.
