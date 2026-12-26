# Phase 3 and 4 plan: Events, Temp and Power

**Goal:** Task Control tells what changed on the PC and what slowed it down (phase 3), and shows temperatures, watts and
electricity cost, live and in history (phase 4).

Spec: [design](../specs/2026-12-26-task-control-design.md) sections 4, 5, 7, 9, 13, 17. UI: [notes](../../ui-notes.md).
Rules: section 0 of the [phase 1 plan](2026-12-26-phase-1-recorder-and-monitor.md), with the test names (`admin_`, `pc_`) and
owner numbers of the [phase 2 plan](2026-12-26-phase-2-apps.md). Milestones "Phase 3: Events" and "Phase 4: Temp and Power".
**[Q1] to [Q14]** mark facts about Windows or a driver that are not proven yet: section 7.

## 1. Needed from the base

### 1.1 For A1 (engine half)

**Stub files:** `src/events/{mod,store,watch,consent,system,browsers,winlog,apps,slow}.rs`,
`src/sensors/{mod,meters,temps,pawnio,driver,split}.rs`. The stubs hold the interfaces of sections 3 and 5 as written there.

**Features of the `windows` crate:** `Data_Json`, `Foundation_Collections`, `Win32_System_EventLog`,
`Win32_Devices_DeviceAndDriverInstallation`, and `Win32_System_Registry`, which A and C ask for too. (All are in 0.101.0.)

**Schema version 2,** in the same transaction as the rest:

```sql
-- kind: events::Kind. app: app.id or NULL. key: what makes two events the same thing (merging). until: end, or = t.
-- detail: lines "Label: value", shown as they are. n: how many were merged.
CREATE TABLE event(id INTEGER PRIMARY KEY, t INTEGER NOT NULL, until INTEGER NOT NULL, kind INTEGER NOT NULL, app INTEGER,
  key TEXT NOT NULL, subject TEXT NOT NULL, detail TEXT NOT NULL, n INTEGER NOT NULL, read INTEGER NOT NULL);
CREATE INDEX event_t ON event(t);
CREATE INDEX event_key ON event(kind,key,t);
CREATE INDEX event_unread ON event(id) WHERE read=0;
-- what the detectors saw last. The row (src,'') says that src has had its silent first run.
CREATE TABLE baseline(src TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(src,key)) WITHOUT ROWID;
INSERT INTO meta VALUES('events_from', <now + 60>);   -- apps first seen before this are not "new"
-- s1, m1, m5 each: ADD COLUMN <name> INTEGER for the 7 new SYS_COLS below, then drop and create m1_sys and m5_sys
```
`events_from` joins `RESERVED`. A file made by `recover` gets it too, so a lost history does not report every app as new.

**`model.rs`** (`NF` stays 16; energy is in units of 0.1 J, temperature in 0.1 °C, both never negative):

```rust
pub const A_ENERGY: usize = 15;                     // app: 0.1 J in this step, CPU and GPU above idle. Kind::Sum
pub const D_TEMP: usize = 10; pub const D_TEMP_PK: usize = 11;       // disk and GPU. Avg(Some(D_TEMP_PK)), Peak
pub const NS: usize = 30;                           // appended to SYS_COLS, in this order:
pub const S_CPU_TEMP: usize = 23;                   // "cpu_temp"     Avg(Some(24))
pub const S_CPU_TEMP_PK: usize = 24;                // "cpu_temp_pk"  Peak
pub const S_E_CPU: usize = 25;                      // "e_cpu"        Sum
pub const S_E_GPU: usize = 26;                      // "e_gpu"        Sum
pub const S_E_EST: usize = 27;                      // "e_est"        Sum: memory, disks, motherboard, fans
pub const S_E_LOSS: usize = 28;                     // "e_loss"       Sum: power supply loss
pub const S_POWER_PK: usize = 29;                   // "power_pk"     Peak: highest of the four sums per second, 0.1 W
pub enum Measure { .., Temp, Power }
```

**`rollup.rs`** (not in A1's file list yet): `APP_KIND[15]` = `Sum`, `DEV_KIND[10]` and `[11]` as above, `1 << A_ENERGY` in
`ACTIVE_MASK`; `SYS_RATE` takes a list of columns instead of two (`(S_POWER_PK, &[25, 26, 27, 28])`, unknown ones count as 0
as long as one is known).

**Arms for the two measures.** Both tabs stay hidden until a value was seen (`SEEN` gets 8 places), so they may merge early.

| Place | `Temp` | `Power` |
|---|---|---|
| `Db::graph` | `cpu_temp`, like CPU; with a device `D_TEMP`, `D_TEMP_PK` | `(e_cpu+coalesce(e_gpu,0)+coalesce(e_est,0)+coalesce(e_loss,0))/n`, peak `power_pk`, only rows where `e_cpu` is known |
| `monitor::total`, `of_device` | `S_CPU_TEMP`; `D_TEMP` | The same four, `S_E_CPU` must be known; no devices |
| `monitor::devices` | Disks and GPUs whose newest entry has `D_TEMP`. "All" is called "CPU" | None |
| `value_text`, `graph::label` | `fmt::temp(v)`: "45 °C" or °F by the setting `temp_unit` (`c`, `f`) | `fmt::watts(v)`: "8.4 W", from 100 W on "185 W" |
| `graph::scale` | 0 to the first of 60, 80, 100, 120 °C that holds the peak | 1-2-5 steps, as Processes |
| App list: `app_value`, sort, mini graph | As CPU: an app has no temperature | `A_ENERGY / n`, text `fmt::watts` |

**Hooks**

```rust
// Shared
pub unread: AtomicU32,  pub events_gen: AtomicU32,     // set by events::store; read by events::unread and the pages
pub cpu_temp: Mutex<sensors::pawnio::State>,
// recorder.rs: Reply gets
Reply::Events(Vec<events::Stored>), Reply::Marks(Vec<events::Mark>), Reply::Power(Vec<sensors::split::PowerPt>), Reply::Costs(sensors::split::Costs)
// Details gets
pub gpu_power_pct: Option<u32>,                        // 0.1 % of the power limit; only while watts are unknown
```
1. `recorder::start` calls `events::start(&shared) -> events::Watcher`; `Threads::stop` ends the sampler, then `Watcher::stop()` (at most 500 ms,
   as `Probe::stop`), then control and the writer. The sampler owns `sensors::start(&shared) -> Sensors`, started and stopped where `Probe` is.
2. The writer, in the job that stores new `Facts` and **before** its `UPDATE app`: `events::apps::on_facts(&shared, conn, app, &facts)`.
3. `Sampler::tick`: `self.sensors.request()` beside `self.probe.request`; `let s = self.sensors.take()` right after `self.probe.take`; it goes
   into `Input` as `sensors: Option<&sensors::Out>`. In `Engine::devices`, each device gets `D_TEMP` from `s.temp(kind, key)`. In
   `Engine::tick`, after the shares of CPU and GPU are final and before `mask`: `self.power.apply(i.sensors, &mut self.sys, &self.dev, &mut self.cur)`.
4. After `engine.tick` returned a row: `self.slow.tick(&self.shared, row.t, &row.sys, &row.dev, &self.engine.cur)`.
5. `sample/disk.rs`: `identity` becomes `pub(crate)` (also C's S6). `apps.rs`: `clean` too, with its length as a parameter.

`Shared::settings`, `Shared::paused` and `WM_SETTINGS` as C asks; `DbJob`, `ask_db`, `write_db`, `Notice::Say` and `Shared::activity` as A plans.
The events thread reads its baseline with `write_db` and a channel sender inside the job. So with the store off, a job must be **dropped**, not kept.

### 1.2 For A2 (window half)

- **Stub files:** `src/ui/{events,event_panel,badges,strip,power,cost}.rs`.
- **Screens:** `Page::Events` is `ui::events::open`, `Panel::Event(id)` is `ui::event_panel::open(shared, id)`, and a new `Panel::Cost`, owner 9 (`0x9000_0000..`), is
  `ui::cost::open(shared)`. The badge of the navigation icon is `events::unread(&shared)`.
- **One more command:** `Cmd::Moment { t: i64, measure: Measure }`: goes to the Monitor page and pins that time in a range of 10 minutes around it.
- **Monitor parts.** `Part` gets `Badges`, `Strip`, `Power`; `ask` stays and `ask_db(part, job)` is added; answers go to `on_reply(m, id, reply)` of that file.
  IDs: `BADGE_IDS 0x4_0000..`, `STRIP_IDS 0x5_0000..`, `POWER_IDS 0x6_0000..0x7_0000`; `LIST_IDS` ends at `0x4_0000`.
  All have `view_changed(m, &old)`, `on_event(m, ev) -> bool`, `on_reply(..) -> bool` and:

```rust
badges::draw(m, g, ui, m.layout.badges, t);            // after the graph; not while the per-core view is open
strip::draw(m, g, ui, m.layout.strip, t);              // same
power::draw_graph(m, g, ui, r, t) -> bool;             // on the Power tab; false: the ordinary graph is drawn
power::items(m) -> Vec<Item>;                          // the details line of the Temp and Power tabs, plus its button
```
- **Layout:** `badges` is a row 18 high between tabs and graph (the graph gives up 6 for it). `strip` is 12 high between graph and time labels, on the CPU
  and GPU tabs only, and only once a temperature was seen; otherwise its height is 0.
- **Icons:** those of A's list cover events and temperature; also `sleep`, `restart`, `money` or the nearest there are.

## 2. Overview

| Task | What | Files it owns | Needs |
|---|---|---|---|
| **E1** | Event type, storing, merging, reading | `events/mod.rs`, `events/store.rs` | A1 |
| **E2** | The waiting thread; camera, microphone, location | `events/watch.rs`, `events/consent.rs` | A1 |
| **E3** | Startup items, services and drivers, hosts file | `events/system.rs` | A1; C's S4 and S5 for real data |
| **E4** | Browser extensions | `events/browsers.rs` | A1 |
| **E5** | Crashes, hangs, start, shutdown, sleep | `events/winlog.rs` | A1 |
| **E6** | New and updated apps, slowdowns | `events/apps.rs`, `events/slow.rs` | A1; A3 for real data |
| **E7** | Events page and event panel | `ui/events.rs`, `ui/event_panel.rs` | A2 |
| **E8** | Badges over the graph | `ui/badges.rs` | A2 |
| **E9** | Gate of phase 3 | `tools/shots.ps1`, spec | all E |
| **P1** | Talk to PawnIO, CPU temperature | `sensors/pawnio.rs`, `assets/pawnio/`, `.gitattributes` | A1, the files of section 8 |
| **P2** | Set the driver up and remove it | `sensors/driver.rs` | A1, the files of section 8 |
| **P3** | CPU and GPU watts; GPU and disk temperature | `sensors/meters.rs`, `sensors/temps.rs`, `sample/gpu.rs` | A1 |
| **P4** | Sensor thread, power split, estimates, cost | `sensors/mod.rs`, `sensors/split.rs` | A1 |
| **P5** | Temperature strip, cost panel | `ui/strip.rs`, `ui/cost.rs` | A2 |
| **P6** | Temp and Power tabs | `ui/power.rs` | A2 |
| **P7** | Critical temperature event | `events/slow.rs` | E6, P4 merged |
| **P8** | Gate of phase 4 | `tools/shots.ps1`, spec | all P |

| Wave | In parallel | |
|---|---|---|
| 1 | E1, E2, E3, E4, E5, E6, P1, P2, P3, P4 | After A1. No file in common: ten agents, together with A3 to A5 and C's engines |
| 2 | E7, E8, P5, P6 | After A2, against stubs and made-up data |
| 3 | P7, E9, P8 | P7 is the only task that edits a file of another |

If agents are few: E1, E2 and P3 first. P1 and P2 wait for the user's answer in section 10.

## 3. Phase 3 interfaces

```rust
// events/mod.rs (E1). The numbers are stored and never change. 40 and up are kept for phase 6.
#[repr(u8)] #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind { NewApp = 1, AppUpdated = 2, Camera = 3, Mic = 4, Location = 5, StartupAdded = 6, StartupChanged = 7, ServiceAdded = 8,
  ServiceRemoved = 9, DriverAdded = 10, DriverRemoved = 11, Hosts = 12, ExtAdded = 13, ExtPermissions = 14, TempHigh = 15, TempOk = 16,
  Slow = 17, Crash = 18, Hang = 19, Start = 20, Shutdown = 21, Sleep = 22, Wake = 23, Unexpected = 24, DiskHealth = 25 }
impl Kind { pub fn from_u8(n: u8) -> Option<Kind>; pub fn title(self) -> &'static str; pub fn about(self) -> &'static str; pub fn icon(self) -> &'static str;
  pub fn gap(self) -> i64; /* seconds, section 4.1 */ pub fn quiet(self) -> bool; /* stored as read */ pub fn group(self) -> Group }
pub enum Group { Apps, Privacy, Startup, Browser, Slow, Crashes, Hardware }        // the filters
#[derive(Clone, PartialEq, Debug)] pub enum Who { Nobody, App(u32), Path(String) } // Path: looked up in `app` when stored
#[derive(Clone, PartialEq, Debug)]
pub struct Event { pub t: i64, pub until: i64, pub kind: Kind, pub who: Who, pub key: String, pub subject: String, pub detail: String, pub n: u32 }
pub fn record(shared: &Arc<Shared>, ev: Event);                                    // from any thread, never blocks
pub fn unread(shared: &Shared) -> u32;
pub fn start(shared: &Arc<Shared>) -> Watcher;  impl Watcher { pub fn stop(self) }

// events/store.rs (E1). All on the writer thread, inside a DbJob.
pub struct Stored { pub id: i64, pub ev: Event, pub app: Option<u32>, pub read: bool }   // an unknown kind number: left out
pub struct Mark { pub t: i64, pub id: i64, pub kind: Kind, pub n: u32 }
#[derive(Default, Clone, PartialEq)] pub struct Filter { pub group: Option<Group>, pub app: Option<u32>, pub unread: bool, pub text: String, pub range: Option<(i64, i64)> }
pub fn put(conn: &Connection, evs: &[Event]) -> Result<()>;                         // merges, see 4.1
pub fn page(conn: &Connection, f: &Filter, before: Option<(i64, i64)>, limit: u32) -> Result<Vec<Stored>>;   // newest first
pub fn one(conn: &Connection, id: i64) -> Result<Option<Stored>>;
pub fn marks(conn: &Connection, from: i64, to: i64, buckets: u32) -> Result<Vec<Mark>>;
pub fn mark_read(shared: &Arc<Shared>, id: Option<i64>);  pub fn clear(shared: &Arc<Shared>);

// events/watch.rs (E2). One thread for every notification of Windows.
pub trait Source { fn arm(&mut self) -> Vec<HANDLE>;                                // asks Windows to signal these at the next change
                   fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>>;         // after a signal, and once at start
                   const SETTLE: Duration; }                                        // quiet time to wait after a signal
pub struct Diff { pub added: Vec<(String, String)>, pub changed: Vec<(String, String, String)>, pub removed: Vec<(String, String)> }
impl Ctx { pub fn diff(&mut self, src: &str, now: Vec<(String, String)>) -> Diff;   // empty on the first run of `src`
           pub fn get(&self, src: &str, key: &str) -> Option<&str>;  pub fn set(&mut self, src: &str, key: &str, value: String); }
pub fn few(evs: Vec<Event>, title: &str) -> Vec<Event>;                             // over 5: one event that lists up to 50

// events/apps.rs, events/slow.rs (E6)
pub fn on_facts(shared: &Arc<Shared>, conn: &Connection, app: u32, new: &Facts);
#[derive(Default)] pub struct Slow { .. }  impl Slow { pub fn tick(&mut self, shared: &Arc<Shared>, t: i64, sys: &SysVals, dev: &[u8], cur: &[Entry]) }
pub struct Held { .. }  pub enum Step { Idle, Began(i64), Going, Ended(i64, i64) }  // pure
impl Held { pub fn new(on: u64, off: u64, secs: i64) -> Held;  pub fn push(&mut self, t: i64, v: Option<u64>) -> Step }
```

## 4. Phase 3 tasks

### 4.1 Rules for all detectors

**Who waits on what.** One thread, `WaitForMultipleObjects`. Windows allows 64 handles in one wait; we use at most 40.

| Handle | Tells | Settle |
|---|---|---|
| 1 | Stop | – |
| 2 | `RegNotifyChangeKeyValue`, with subkeys: `ConsentStore` in HKCU and HKLM | 1 s |
| 5 | The same: the three `Run` keys and `StartupApproved` in HKCU and HKLM | 2 s |
| 3 | `FindFirstChangeNotificationW`: both startup folders; `System32\Tasks` with subfolders | 5 s |
| 1 | `RegNotifyChangeKeyValue`, names only, no subkeys: `HKLM\SYSTEM\CurrentControlSet\Services`. A subkey comes and goes with a service or driver | 5 s |
| 1 | Folder `System32\drivers\etc` | 2 s |
| 2 | `EvtSubscribe` with a signal event: Application and System log | 1 s |
| up to 25 | Folder names below `Extensions` of each browser profile | 10 s |

Not on this thread: app events run where the facts are stored (writer), slowdowns are arithmetic on the sampler thread, disk health is C's. Nothing polls.
The only timer: once an hour, look for new browser profiles and arm again what failed. While `Shared::paused`, a signal is remembered and looked at afterwards.

**Reading.** Arm first, then scan, or a change in between is lost. A scan that fails or is incomplete changes nothing and is tried at the next signal or hour. Something
missing counts as removed only if a second scan 10 s later misses it too.

**First run.** The first complete scan of each `src` is stored without events. Events and the new baseline go into one transaction, so an end in between
neither loses nor repeats one. A browser profile is a `src` of its own: a new one is silent too.

**Merging** (`store::put`). An event with the kind and key of a stored one, that begins at most `gap` after its `until` and at most 24 hours after its `t`, does not make a row:
`until` grows, `n` adds up, `detail` is replaced if not empty, and it is unread again. `n` = 0 means "the same one goes on": it never touches `read`.
Text from outside (extension names, registry values, log fields) goes through `apps::clean`; `subject` holds at most 128 characters, a detail line 512, `detail` 8 KB.

| Kind | Key | Gap | Against a flood |
|---|---|---|---|
| New app | App ID; from the 4th of one publisher or, unsigned, one folder within 10 minutes: that name | 10 min | Files of Windows (valid Microsoft signature, under the Windows folder): one event per day for all |
| App updated | App ID; files of Windows as above | 1 h | A move to a new version folder is an update, not a new app |
| Camera, microphone | App and device | 10 min | |
| Location | App | 1 h | |
| Startup, service, driver, extension | The item | 0 | `few`: more than 5 in one scan become one event |
| Hosts | – | 10 min | At most 20 lines each way |
| Slowdown | Measure | 5 min | |
| Crash, hang | Path | 24 h | Measured here: 391 crashes in 14 days, 328 of them one program. They become about 14 rows |
| Temperature | Sensor | 5 min | |
| Start, shutdown, sleep, wake | – | 0 | Stored as read |

A program that starts and ends every second is new only once: it has facts after the first time.

### E1. Events: type and storage
- **Steps:** interface above. `record` is `shared.write_db` of `put` in one transaction; `put` finds the row to merge through `event_key`, looks a `Who::Path` up in `app`, then sets
  `Shared::unread` and raises `events_gen`. `page` joins `app`, so `text` also finds an app's name. `marks` returns one mark per bucket: the newest event in it and the count.
- **Edge cases:** log events arrive with an old `t`; the clock goes back (merging needs `ev.t >= old.t - 60`); store off: nothing, no error; a kind from a later version is left out.
- **Tests:** each merge rule at its limit; `n` = 0; 24 hours end a chain; paging over equal `t`; every filter alone and together with 5,000 events under 20 ms; `%` and `_` in the search text
  are plain characters; clear leaves `baseline`.
- **Commit:** `feat: add event storage`

### E2. Waiting thread and consent
- **Steps:**
  1. `Ctx` loads the baseline once through `write_db` with a channel. The channel closed: store off, the thread ends.
  2. Loop: wait, note what is signalled, arm it again, scan when its settle time has passed (a source that never rests is scanned after 5 settle times). Low priority, as the writer's `Background`.
  3. A panic or error in one source must not end the others: each scan returns `Result`; three failures in a row leave it to the hourly try.
  4. Consent: `HKCU` and `HKLM` `\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{webcam,microphone,location}`: subkeys are package families; under `NonPackaged` paths
     with `#` for `\`. `LastUsedTimeStart` newer than `LastUsedTimeStop`, or a stop of 0, means in use. The event begins at the start time; at the end it is recorded again with `n` = 0 and
     `until`. Baseline value: the last start time.
  5. It also sets `Shared::activity` (`i64::MAX` while in use) and the `activity` table. A package gets its app by the folder `\WindowsApps\<name>_...__<hash>\` in `app.path`; none found: `Who::Nobody`
     and the family name as subject.
- **Edge cases:** the user is not the one who elevated (another account's `HKCU`): then these are that account's events, and `about` says nothing wrong; a key that is deleted while watched; "in use" left over from a crash: only
  believed while the app has a process.
- **Tests:** pure: table of start and stop times to events and activity, path decoding. Thread: a test source with an event handle, 100 signals in a second give 1 scan; a source that fails; stop within 100 ms. Live:
  a key of ours under `HKCU\Software\TaskControlTest` signals. Handle count unchanged after 100 arm rounds.
- **Proof:** CPU time of the thread over 10 minutes under 50 ms; private bytes under 1 MB more. **Commit:** `feat: watch windows for changes and device use`

### E3. Startup, services, hosts
- **Startup:** `system::startup::list()`. Key: `source` and `id`; value: `command` and `enabled`. Added: event. Command changed, or switched from off to on: "changed", also when the user
  did it in Task Control. Switched off or removed: no event, only the baseline.
- **Services and drivers:** `system::services::list()`. Key: `id`; value: `path`. Only added and removed; a new path for a known one is not in the spec. Left out: per-user copies, whose name is that of another service plus `_` and
  hex digits (24 of 832 here, new at each logon).
- **Hosts:** the file, at most 8 MB. Up to 256 KB the text is the baseline and lines are compared as a set, trimmed, comments too. Above that only the hash is kept and the event says "changed, too large to compare".
- **Edge cases:** a program that writes its Run value at every start with the same text: no event; the hosts file replaced by rename, deleted, or locked while being written (try again after 2 s, three times).
- **Tests:** pure diffs with made-up lists: a Windows update with 40 new drivers gives one event; `CDPUserSvc_5f3a1` is left out and `my_abc` with no `my` is not; hosts with 3 added and 1 removed line, CRLF against LF. No test
  writes to the real hosts file. `admin_`: a service made by the test (as in S5) gives "added", then "removed".
- **Commit:** `feat: record startup, service and hosts changes`

### E4. Browser extensions
- **Where:** Chrome, Edge, Brave, Vivaldi and Helium (`imput\Helium`, found on this PC) under `%LOCALAPPDATA%\...\User Data\<profile>\Extensions\<id>\<version>\manifest.json`; Opera and Opera GX under `%APPDATA%\Opera Software`; Firefox under
  `%APPDATA%\Mozilla\Firefox\Profiles\<profile>`: watch `extensions\`, read `extensions.json`. The folders come from `SHGetKnownFolderPath`. The browsers' `Preferences` file is not watched: it changes every few seconds.
- **Steps:** key: ID; value: version, then the sorted permissions. On a signal only IDs whose set of version folders changed are read. Newest version counts. Added: event with name, version, permissions, browser and profile. New permission in `permissions`,
  `host_permissions` or content script matches: "asks for more permissions" with only the new ones. A new version with the same permissions updates the baseline silently.
- Read JSON with `Windows.Data.Json` (part of Windows, no new dependency). [Q1] Names like `__MSG_name__` come from `_locales/<default_locale>/messages.json`.
- **Limits:** manifest and messages 1 MB, `extensions.json` 4 MB, 1,000 extensions per profile, 25 profiles. A bigger or broken file: the extension is reported by its ID.
- **Edge cases:** an update leaves both version folders for a while; the browser is removed (watch ends, no event); links in the folders are not followed.
- **Not seen:** extensions loaded unpacked by a developer or switched on and off. Named in the text of the event kind.
- **Tests:** a made-up profile in a temp folder: first run silent, one added, 300 added give one event, more permissions, fewer permissions, broken JSON, name from locale. Ignored `pc_`: 14 extensions of this PC are found, first scan under 200 ms.
- **Commit:** `feat: record browser extension changes`

### E5. Windows logs
| Log | Provider and ID | Event |
|---|---|---|
| Application | `Application Error` 1000: `AppName`, `AppPath` (10), `ModuleName`, `ExceptionCode` | Crash |
| Application | `Application Hang` 1002: `ExeFileName` (5), `HangType` | Hang |
| System | `Microsoft-Windows-Kernel-General` 12, 13 | Start, shutdown |
| System | `User32` 1074 | Who asked for it and why: goes into the detail of the shutdown that follows within 10 minutes |
| System | `Microsoft-Windows-Kernel-Power` 41 | Unexpected shutdown. `EventLog` 6008 says the same again and is not read |
| System | `Microsoft-Windows-Kernel-Power` 42, 107 | Sleep, wake [Q2] |
- Always filter by provider **and** ID: other programs log 1000 and 1002 as well (71 times in 14 days here). Fields are taken by name, else by the place in brackets, checked on this PC.
- **Steps:** a query with these filters per log, `EvtSubscribeStartAfterBookmark`; the bookmark is the baseline (`log-app`, `log-sys`), stored in the same transaction as the events. First run or a log that was cleared: from the present start of Windows. At most
  500 records per scan, then the next. This is how the restart that ended Task Control itself gets into the list.
- **Tests:** pure: from field lists to events, with missing fields; 1074 plus 13; 328 crashes over 14 days through `put` give at most 15 rows. Live: subscribing and one scan of this machine's logs under 200 ms, no handle left.
- **Commit:** `feat: record crashes, hangs and restarts from the windows log`

### E6. App events and slowdowns
- **`on_facts`** reads the stored row before it is overwritten:

  | Stored | New | Result |
  |---|---|---|
  | `sign` NULL, `first_seen` before `events_from` | any | Nothing: known before |
  | `sign` NULL, later | same file name and `same_maker` as a known app at another path | App updated, with both folders |
  | `sign` NULL, later | else | New app. "Unsigned" is shown from the app's `sign`, no kind of its own |
  | hash known | another hash | App updated, with old and new version |
  | hash known | same hash, other time | Nothing |
  | hash unknown on either side | other size or version | App updated |
  | any | file could not be read | Nothing |
- **Slowdown:** `Held` with CPU and memory (90% on, 85% off) and disk active time (95%, 90%), 30 s. Off after 10 s below. An unknown value or a gap of more than 5 s ends it. Recorded at `Began` (so it is there while it lasts), every 60 s and at `Ended`, the later
  ones with `n` = 0. Only while a value is above the limit, use per app is added up; the event names the app with most, and its share. Key: measure. Detail: highest value, average, the next two apps.
- **Edge cases:** memory above 90% all day is one event; the slowest disk counts, and is named; at pause, sleep or exit an open one is closed.
- **Tests:** the table row by row; four new apps of one maker in a minute; an installer's `is-A1B2C.tmp\setup.exe` seen twice; `Held`: 29 s, 30 s, one second below starts the 30 s again, flapping around 90, a gap; `Slow::tick` below the limits allocates nothing and takes under 2 µs (ignored).
- **Commit:** `feat: record new and updated apps and slowdowns`

### E7. Events page and event panel
- **Page** (`events-light.jpg`): search; filter menu with the groups of `Kind` (the slowdown finder and the crash and restart log are two of them); app filter from `Event::Filter`; "Unread only"; "Mark all as read"; "Clear all", which asks. Rows of 40 px in one card per
  day: time, icon in its color, `kit::app_name` or the subject, "x12" if merged, title at the right. Unread: tinted, a colored left edge **and** a dot with the name "unread". Opening one marks it as read.
- Loads 200 at a time, more near the end; loads again when `events_gen` changed, with the scroll position kept on the same event. Only rows in view are drawn.
- **Panel** (`event-details-light.jpg`): time or time span with duration, one sentence, card "App info" (opens the app's panel), card with the lines of `detail`, card "About" with `Kind::about`. "Show on graph": `Cmd::Moment` with memory, disk, CPU or temperature by kind.
- **Edge cases:** no events yet; no hit; the event is cleared while its panel is open; the app is unknown; a day changes at midnight and by time zone.
- **Tests:** grouping by local day; filter texts; keyboard through rows and cards; late answers are dropped; pictures in both themes, empty and full.
- **Commit:** `feat: add events page and event details`

### E8. Badges
- **Steps:** ask `marks` with one bucket per 26 px when view, width or `events_gen` changes; at each tick the badges only move. Neighbors closer than 26 px merge into a count (99+). One new app: green "+1"; one event: its icon; more: the count, `t.badge` colors. A thin line down the graph.
  Click on one: `Panel::Event`. On a count: a menu with up to 10 titles and times, then "All events".
- Start, shutdown, sleep and wake are not marked: the gap in the graph shows them.
- **Tests:** merging by place; order by time; edge of the plot; a widget per badge with a name such as "6 events, 5:06"; `list_speed` and the mouse-move measurement not worse.
- **Commit:** `feat: show events above the graph`

### E9. Gate of phase 3
As T21 of phase 1, plus: a first start with an empty data folder gives no events in 5 minutes apart from real ones; the user installs one harmless program and one extension and finds both events. Tray memory still under 15 MB.

## 5. Phase 4 interfaces

```rust
// sensors/mod.rs (P4). Its own thread, woken by the sampler each second, as Probe is. No wait in the sampler.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Out { pub cpu_temp: Option<u32>, pub temps: Vec<(u8, String, u32)>,       // 0.1 °C; device kind, key
  pub e_cpu: Option<u64>, pub e_gpu: Option<u64>,                                     // 0.1 J in the last second
  pub gpu_pct: Option<u32>,                                                           // 0.1 % of the power limit
  pub idle: (u32, u32),                                                               // CPU, GPU watts when idle, 0.1 W
  pub set: split::Set }                                                               // settings and parts
impl Out { pub fn temp(&self, kind: u8, key: &str) -> Option<u32> }
pub fn start(shared: &Arc<Shared>) -> Sensors;
impl Sensors { pub fn request(&mut self);  pub fn take(&mut self) -> Option<Out>;  pub fn stop(self) }
pub fn set_cpu_temp(shared: &Arc<Shared>, on: bool) -> Result<(), String>;            // blocks; for the switch in Settings, through Shared::work
pub fn calibrate(shared: &Arc<Shared>, wall_w: Option<u32>) -> Result<u32, String>;   // stores and returns the watts of motherboard and fans

// sensors/split.rs (P4). Pure, apart from the two reads at the end.
#[derive(Default)] pub struct Power { .. }                                            // a field of Engine: the parts of 0.1 J not given out yet
impl Power { pub fn apply(&mut self, s: Option<&Out>, sys: &mut SysVals, dev: &[Entry], cur: &mut [Entry]) }
pub fn split(above_mj: u64, uses: &[(u32, u64)]) -> Vec<(u32, u64)>;                  // by share; the sum is never above `above_mj`
pub struct Set { pub ram: u32, pub disks: Vec<(u32 /*device*/, Part)>, pub board_w: u32, pub efficiency: u32 }
pub enum Part { Nvme, Ssd, Hdd }
pub fn estimate(set: &Set, dev: &[Entry]) -> u64;                                     // mW
pub fn loss(dc_mw: u64, efficiency: u32) -> u64;
pub fn board_from_wall(wall_w: u32, efficiency: u32, without_board_mw: u64) -> u32;   // never below 0
pub struct Idle { .. }  impl Idle { pub fn push(&mut self, now: i64, minute_avg: u32) -> u32; pub fn load(s: &str) -> Idle; pub fn save(&self) -> String }
pub struct PowerPt { pub t: i64, pub n: u32, pub cpu: f64, pub gpu: Option<f64>, pub est: f64, pub loss: f64 }    // watts
pub struct Costs { pub days: Vec<(i64, u64)>, pub apps: Vec<(u32, u64)>, pub total: u64, pub secs: u32 }          // 0.1 J; secs recorded
pub fn graph(conn: &Connection, level: Level, from: i64, to: i64, buckets: u32) -> Result<Vec<PowerPt>>;
pub fn costs(conn: &Connection, from: i64, to: i64) -> Result<Costs>;                 // at most 31 days
pub fn price(dj: u64, per_kwh: f64) -> f64;

// sensors/meters.rs, temps.rs (P3)
pub struct Cpu { .. }   impl Cpu { pub fn open() -> Option<Cpu>;   pub fn read(&mut self) -> Option<u64> }        // 0.1 J since the start, all packages
pub struct Nvml { .. }  impl Nvml { pub fn open() -> Option<Nvml>; pub fn read(&mut self) -> Option<u64> }        // the same, all NVIDIA cards
pub struct Disks { .. } impl Disks { pub fn refresh(&mut self);    pub fn read(&mut self) -> Vec<(String, u32)>;  pub fn parts(&self) -> Vec<(String, Part)> }
// sample/gpu.rs
impl Gpus { pub fn perf(&mut self) -> Vec<(String /*key*/, Option<u32> /*0.1 °C*/, Option<u32> /*0.1 %*/)> }

// sensors/pawnio.rs (P1), sensors/driver.rs (P2)
#[derive(Default, Clone, PartialEq, Debug)]
pub enum State { #[default] Off, Working, Ready { version: String, ours: bool }, NotInstalled, NoAnswer(String), Unsupported }
pub struct Pawn { .. }  impl Pawn { pub fn open() -> Result<Pawn, State>;  pub fn cpu_temp(&mut self) -> Option<u32> }
pub fn install() -> Result<(), String>;                                               // driver.rs
#[derive(Clone, Copy, PartialEq, Debug)] pub enum Removal { Removed, NotOurs, InUse, AfterRestart }
pub fn remove() -> Result<Removal, String>;                                           // driver.rs; `pub use` in pawnio.rs, where C looks for it
```

**Settings** (names of plan C, whose S9 draws the controls): `cpu_temp` (`1` or missing = off), `temp_unit`, `temp_max_cpu` (missing: no limit, see section 10), `temp_max_gpu` 90, `temp_max_disk` (missing: the drive's own warning
value, else 70), `price_kwh`, `currency` (missing: the sign of the Windows region), `psu_efficiency` 90, `wall_watts`. Ours, without a control: `board_watts` 25, `idle_watts`. So `ui/settings_power.rs` of plan A is not needed.

**What it costs in the history.** Measured with SQLite on the made-up rows of `db.rs` (130 apps, 24 active, here with 6 disks and one GPU as on this PC):

| Level | Before | With phase 4 | If energy were in mJ |
|---|---|---|---|
| Seconds, 3 days | 96 MB | 125 MB | 133 MB |
| Minutes, 30 days | 131 MB | 133 MB | 133 MB |
| 5 minutes, per year | 318 MB | 326 MB | 326 MB |

So about 30 MB once and 8 MB a year. In a 5-minute row energy adds about 180 bytes for all apps. The unit 0.1 J keeps the numbers short; what is smaller is carried to the next second, not lost. Old rows need no change: their new
columns are NULL ("no data") and their app entries lack bit 15. P4 repeats this with `bench_page_size` and real code.

## 6. Phase 4 tasks

### P1. PawnIO: reading the CPU temperature
**Known from this PC** (version 2.2.0 is installed here by another program, and it runs with Memory Integrity switched on): device `\\.\GLOBALROOT\Device\PawnIO`, open to administrators and SYSTEM only. Two control codes, both found in its library:
`0xA1B22084` loads a module (input: its bytes), `0xA1B22104` runs a function (input: name in 32 bytes, then u64 values; output: u64 values). Each handle has its own module. No library of PawnIO is needed.
- **Steps:**
  1. The files of section 8 in `assets/pawnio/`, with `README.txt` (versions, SHA-256, addresses, where the source is) and the license texts. `.gitattributes`: `assets/pawnio/** -text`, or Git changes line ends and breaks the signature. The module goes into the
     program with `include_bytes!`. A test compares size and hash.
  2. `Pawn::open`: CPU is AMD family 17h, 19h or 1Ah (`cpuid`), else `Unsupported`. Open, load. No device: `NotInstalled`. Refused (old version, blocked driver, wrong module): `NoAnswer` with the reason in words. An installed copy is used whatever its version; it is never replaced.
  3. Read SMN address `0x00059800` with `ioctl_read_smn`. Temperature = bits 31..21 × 0.125 °C, minus 49 °C if bit 19 is set or bits 17 and 16 both are. [Q3] Below 0 or above 125 °C counts as a failed read.
  4. Other monitoring programs use the same register pair. Hold the mutex `Global\Access_PCI` around the read, wait at most 10 ms, else skip this second. [Q4]
- **Only this function** is called: no writes, no other registers. The module can do more; we do not.
- **Edge cases:** the other program removes its driver while we run (3 failures, then `NotInstalled`, look again each minute); sleep; two CPUs (first only).
- **Tests:** pure: decoding table, input layout. `pc_cpu_temp`: 60 readings, all between 20 and 100, printed beside HWiNFO by the user; time per read under 0.2 ms.
- **Commit:** `feat: read cpu temperature through pawnio`

### P2. PawnIO: set-up and removal
The driver itself is only three files of together 150 KB (`PawnIO.sys`, `.cat`, `.inf`), signed by Microsoft. The 3.4 MB of the spec are its installer, which we do not need. The program grows from 2.4 to about 2.6 MB, so the 5 MB limit in `tools/budget.ps1`
stays as it is and counts everything.
- **`install`,** only after the user said yes, only if there is no device and no service `PawnIO`:
  1. Write the three files to `<data folder>\driver\` (administrators only), keep them open without write sharing, read them back and compare with the carried bytes; `facts::read` of the `.sys` must say `Valid` with a Microsoft signer.
  2. Device by code: `SetupDiCreateDeviceInfoW` in class `{62f9c741-b25a-46ce-b54c-9bccce08b6f2}`, hardware ID `Root\PawnIO`, `DIF_REGISTERDEVICE`, then `UpdateDriverForPlugAndPlayDevicesW` with the `.inf`. Windows checks the signature again, here and at each load. [Q5] [Q6]
  3. Write `Driver` = 1 under `setup::STATE_KEY` **before** step 2, so an end in between still counts as ours. Any failure: undo, reason in words, everything else works. Delete the folder at the end.
- **`remove`:** `Driver` is not 1: `NotOurs`. `Uninstall\PawnIO` exists in the registry: another program ran the official set-up since: forget the mark, `NotOurs`. Else close our handle, ask Windows to remove the device; refused because another program has it open: `InUse`, all stays [Q7]; else
  remove the driver package too (`DiUninstallDriverW`), delete the mark. A restart needed: `AfterRestart`.
- **The question:** "To read the CPU temperature, Task Control has to install a driver (PawnIO, by namazso, signed by Microsoft). It can be removed at any time here or by removing Task Control." Install, or Cancel. If a copy is there already, no question: "Using the PawnIO that is installed".
- **Tests:** pure: the decision table of `remove`. `admin_driver_round_trip` runs **in CI only** (it skips itself if a PawnIO is there, as on this PC): install, open the device, install again changes nothing, remove, no device, service or package left; the same with an error planted after each step.
- **Commit:** `feat: set up and remove the pawnio driver`

### P3. Watts, GPU and disk temperatures
- **CPU watts:** the energy meter device, not the performance counters, which would load several libraries. `CM_Get_Device_Interface_ListW` for `GUID_DEVICE_ENERGY_METER` (12 here, one per core), version 2, channel names from the metadata; take each channel whose name ends in `_PKG`; one
  `IOCTL_EMI_GET_MEASUREMENT` per second. Energy is a running total in 10⁻¹² Wh. [Q8] If it fails: the `Energy Meter` counter through PDH, as tried in the spike.
- **GPU temperature and share of the power limit:** `Gpus::perf` with `KMTQAITYPE_ADAPTERPERFDATA`. A reading of 0 is "not reported". [Q9]
- **GPU watts:** `LoadLibraryExW` with the full path `<system folder>\nvml.dll` (here 1.6 MB, writable only by Windows' installer) and `LOAD_LIBRARY_SEARCH_SYSTEM32`, never a name alone, never another folder. `nvmlInit_v2`, then `nvmlDeviceGetTotalEnergyConsumption` (mJ) per card, or `nvmlDeviceGetPowerUsage` times the time passed. [Q10]
  First measure what NVML costs. Over 3 MB of private memory or 0.02% CPU: read only the power limit once, unload it, and use limit × share from Windows, if that is within 3% of `nvidia-smi`.
- **Without NVML** (AMD, Intel, no driver): GPU watts are unknown. The Power tab shows "GPU at 35% of its power limit" and the total says "without GPU". Nothing is invented.
- **Disk temperature:** `IOCTL_STORAGE_QUERY_PROPERTY` with `StorageDeviceTemperatureProperty`, index 0, every 30 s, one disk after another; the value is repeated in between. `0x8000` is "not reported"; then the temperature of C's `disks::read`, once a minute. Never a sleeping disk: `GetDevicePowerState` first. [Q11] Keys from
  `sample::disk::identity`. `parts`: seek penalty and bus type.
- **Edge cases:** the NVIDIA driver is updated while we run (error code: unload, try again after a minute); a second GPU; a disk that is pulled out; counters that go back.
- **Tests:** pure: metadata bytes to channels, energy to 0.1 J without drift over 100,000 steps, `0x8000`. Ignored, each prints: CPU watts against `Get-Counter '\Energy Meter(RAPL_Package0_PKG)\Power'`; GPU against `nvidia-smi`; disks; memory and time of each source; 1,000 rounds leave no handle.
- **Commit:** `feat: read watts and temperatures`

### P4. Sensor thread, power split, cost
- **Thread:** one reading per request, a new request replaces the old one, 500 ms to stop, as `Probe`. Three failures in a row switch a source off for a minute (spec 13), each source for itself. A result that is not ready for this second: temperatures of the last one if under 3 s old, energy unknown. A result that covers up to 2.5 s
  is turned into energy per second; longer (sleep, stall): unknown.
- **`apply`:** sets `S_CPU_TEMP`, `S_E_*`, `S_POWER_PK` stays empty in seconds. Per app: CPU energy above idle by `A_CPU`, GPU energy above idle by `A_GPU`. The rest (idle, parts, loss) stays in no app and is shown as "Idle and system" = the four sums minus all apps. CPU energy unknown: no app energy at all.
- **Idle watts:** the lowest minute average of this and of last week, for CPU and GPU, kept in `idle_watts`. Until the PC has been idle once, too little goes to the apps, never too much.
- **Estimates:** memory 2 W per module (count from the firmware table, else 2); NVMe 1 W idle to 6 W at 100% active; SATA SSD 0.5 to 3 W; hard disk 5 to 7 W, asleep 1 W; motherboard and fans `board_watts`. Loss = watts × (100 / efficiency − 1). [Q12]
- **Wall reading:** the average of the last 60 s without the board: board = reading × efficiency − that, at least 0. Fewer than 30 s known: refused with a reason.
- **`costs`:** days and total from the `_sys` index; apps by decoding the rows of the best level (minutes up to 1 day, else 5 minutes: about 9,000 rows a month). `shortcut: per app at most 31 days; a year would read 300 MB. Add a table per day if that is asked for`.
- The price of today is used for all history.
- **Tests:** the sum of apps, idle and system, and loss equals the total exactly, for 1,000 made-up rows; one app with 100%; no app; an app of 0.04 W gets 14.4 J in 6 minutes; a gap; rollup of 60 seconds equals their sum; `loss` at 50, 90, 100; `board_from_wall` below 0; `Idle` over three weeks with a game day; a month of `costs` under 150 ms
  (ignored); price with 0 and none; a day with a clock change has 23 or 25 hours.
- **Proof:** size table of section 5 again with the real code; budget: under 0.05% CPU more. **Commit:** `feat: add sensor thread and power split`

### P5. Temperature strip and cost panel
- **Strip:** on CPU and GPU, under the graph over the same time. 3 px, up to 8 px and from accent to red between 60 °C and the critical value; the last value at the right ("38 °C"). Asks `Query::Graph` with `Temp`; for GPU the selected device or the first one; seconds from the ring. No data: nothing drawn. The tooltip of the graph gets a line "CPU 62 °C" (`timebar::spoken`
  too, so the screen reader has it): one line in `timebar.rs`, agreed with whoever has that file.
- **Cost panel:** today, yesterday, this month, last 31 days: kWh and money (only kWh without a price, with a button that opens Settings); bars per day; apps by energy with icon, kWh and money, "Idle and system" as its own row; "Estimate" in the title and "~" before estimated parts; "Recorded 31 of 35 hours" if there are gaps.
- **Edge cases:** no price; "0,30" and "0.30"; less than a cent: "< 0.01"; a day with a clock change.
- **Tests:** strip color and height at 59, 60, 95 °C; sums equal `Costs::total`; pictures in both themes. **Commit:** `feat: add temperature strip and cost panel`

### P6. Temp and Power tabs
- **Temp:** the ordinary graph with the device button: CPU, each GPU, each disk. Details line: all sensors with a name. CPU temperature not on: the button "Turn on CPU temperature" asks as in P2, then `Shared::work(set_cpu_temp)`; the state in words while it works and if it failed. The tab appears as soon as any temperature is known.
- **Power:** stacked from below: CPU, GPU, estimated parts, loss, in four tones with a key that names each and its watts (not by color alone); total at the top. Data: `split::graph` for history, ring for live. Old times without data are "no data". Details line: "CPU 84 W, GPU 210 W, ~Parts 31 W, ~Loss 36 W, today 1.9 kWh", button "Cost".
- The app list shows watts per app with "~", and "Idle and system" as the first line above the groups if `list.rs` allows a fixed row; else only in the cost panel.
- **Tests:** stacks add up to the total line; GPU unknown; one layer zero; tooltip lists the parts; at 640 wide the line is cut with "…"; pictures. **Commit:** `feat: add temperature and power tabs`

### P7. Critical temperature event
- **Files:** `events/slow.rs`, after E6 and P4. `Held` per sensor: on at limit − 3 °C, off at limit − 5 °C, 60 s. `TempHigh` at the start, `n` = 0 while it lasts, `TempOk` when it has been below for 60 s. `Notice::Say`, warning, at most once in 30 minutes per sensor. Names the sensor and the app with most CPU or GPU use, disks none.
- **Edge cases:** the limit is changed while it is high; a sensor that fails is not "back to normal"; 0.1 °C and °F.
- **Tests:** 59 s, 60 s, 2 °C below, gap, limit change. **Commit:** `feat: warn about critical temperatures`

### P8. Gate of phase 4
As E9, plus: temperatures and watts within 3 °C and 5% of HWiNFO and `nvidia-smi`, idle and under load; soak for an hour with CPU temperature on; Task Control next to HWiNFO for 10 minutes without odd values in either; the license check of spec section 4.

## 7. To prove

| | Statement | Smallest test | If false |
|---|---|---|---|
| Q1 | `Windows.Data.Json` works on our thread without a window and gives its memory back | E4: 100 files of 1 MB, private bytes before and after | A reader of about 120 lines for the fields we need |
| Q2 | Sleep and wake are Kernel-Power 42 and 107 here | This PC has not slept for 14 days: the user sends it to sleep once | `Power-Troubleshooter` 1 for wake; 506 and 507 on PCs with modern standby |
| Q3 | The module `AMDFamily17` reads this Ryzen 9000 (family 1Ah) and the formula holds | `pc_cpu_temp` beside HWiNFO | Temp tab with GPU and disks only, as the spec says |
| Q4 | The mutex `Global\Access_PCI` is what HWiNFO and others use | P8, side by side | Drop values that jump more than 30 °C in a second |
| Q5 | Set-up by code works without any window | `admin_driver_round_trip` in CI | Carry the official installer (3.4 MB) and run it with `-install -silent`; then the size limit must not count it |
| Q6 | A driver signed through Microsoft's hardware program raises no question at set-up | Same | As Q5 |
| Q7 | Removing the device is refused while another program has it open | Same, with a second process holding it | Leave the driver and say how to remove it |
| Q8 | The energy meter device gives a running total each second, equal to the counter | P3 | PDH counter |
| Q9 | NVIDIA's driver fills in temperature and power there | P3: print `perf` | Temperature from NVML; the strip is hidden without it |
| Q10 | NVML gives running energy for the RTX 5080, with small memory use | P3 | Power × time, or the limit method in P3 |
| Q11 | The temperature query answers for the SATA drives and does not wake a sleeping one | P3 on the hard disk here, state before and after | Only NVMe, others through C's `disks::read` while awake |
| Q12 | The estimates are near | The user's wall meter once | Correct the constants |
| Q13 | Names-only notification of `Services` fires for drivers too | E3 `admin_` | `SubscribeServiceChangeNotifications` |
| Q14 | A watched browser folder can still be deleted by its uninstaller | E4: delete a watched temp folder | Close and open the watch on each signal |

## 8. Files from outside
Nothing is downloaded by the program or by an agent. Needed once, after the user agrees:

| File | Size | From |
|---|---|---|
| `PawnIO.sys`, `PawnIO.cat`, `pawnio.inf`, version 2.2.0 | 136,504 + 11,735 + 1,214 bytes | **Already on this PC:** `C:\Windows\System32\DriverStore\FileRepository\pawnio.inf_amd64_a72a2f969b8b7496\`. SHA-256 begins `fca6e7d5`, `a37d4684`, `7c1c203e`. Same files in the official set-up: `pawnio.eu`, project `namazso/PawnIO.Setup` on GitHub |
| `AMDFamily17.bin` | a few KB | Releases of `namazso/PawnIO.Modules` on GitHub. The driver itself refuses a module that is not signed by its author |
| License texts: GPL 2 with the exception, LGPL 2.1 | – | The projects `namazso/PawnIO` and `namazso/PawnIO.Modules`, at the tags of these versions |

They go **into the repository**: CI has to build the program, and the exact files must be known. It is private, so this passes nothing on. Before the program or the repository is given to others: license texts and `README.txt` shown in About, and the matching source of both projects offered, best as a copy of the two tags beside the release.
The addresses are from memory and have to be looked at first.

## 9. Tests for the user, once
Administrator prompt, `cargo test --release --lib pc_ -- --ignored --test-threads=1 --nocapture`. None changes a Windows setting.

| Test | What it does |
|---|---|
| `pc_cpu_temp` | Reads one register through the installed PawnIO, 60 times |
| `pc_meters` | Prints watts and temperatures of all sources for 30 s |
| `pc_extensions` | Lists the extensions found, reads only |

`admin_` tests (a test service, the driver round trip) run in CI. The driver round trip does nothing on this PC, because another program's PawnIO is here. By hand: sleep and wake once; a wall meter reading, if there is a meter.

## 10. Decisions to check, and questions
1. **PawnIO without its installer** (150 KB instead of 3.4 MB); the installer is only the way out. The spec says 3.4 MB in sections 1 and 4: correct it.
2. **The files in the repository,** the driver copied from this PC. May that be done, and may `AMDFamily17.bin` and the license texts be downloaded?
3. **No critical CPU temperature until the user sets one.** Decided: a Ryzen 9900X is made to reach about 95 °C under full load, so a
   built-in limit would warn during normal work. GPU and disks have limits from the start.
4. CPU temperature is off until the user turns it on, also where PawnIO is there already.
5. New files of Windows make one event a day, not one each.
6. Start, shutdown, sleep and wake never count as unread.
7. Cost per app covers at most 31 days, at today's price.
8. Which program installed PawnIO here is not known. It is used and left alone.

**Left out:** GPU energy per card, more than one CPU, temperature of single cores, events for extensions switched on or off, RunOnce, Intel CPU temperature (needs another module).
