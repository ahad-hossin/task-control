# Phase 5 plan: System and setup

**Goal:** Task Control starts at logon without a prompt, can stand in for Windows Task Manager, and shows startup
apps, services, disk health and file locks. All settings are in one panel, and everything can be undone.

Spec: [design](../specs/2026-12-26-task-control-design.md) sections 3, 7, 8, 10 to 13 and 17. Rules: section 0 of the
[phase 1 plan](2026-12-26-phase-1-recorder-and-monitor.md), with these changes: the milestone is "Phase 5: System and
setup", S1 and S2 may add the build lines named in them, and otherwise the base owns `Cargo.toml` and `src/lib.rs`.
The base is A1 (engines) and A2 (window) of the [phase 2 plan](2026-12-26-phase-2-apps.md). Test names as there: `admin_*`
runs in CI, `pc_*` only on this PC, by the user.

**[P1] to [P12]** mark Windows facts that are not proven yet. Section 6 has the test and the way out for each.

## 1. Needed from the base

**Stub files:** `src/reg.rs`, `src/setup.rs`, `src/setup/task.rs`, `src/setup/taskmgr.rs`, `src/system/mod.rs`,
`src/system/{startup,services,disks,locks}.rs`, `src/ui/system.rs`, `src/ui/settings.rs`, `src/ui/keys.rs`. The stubs hold
the interfaces of section 3 as written there.

**Features of the `windows` crate:** `Win32_System_Registry`, `Win32_System_TaskScheduler`, `Win32_System_Services`,
`Win32_System_RestartManager`, `Win32_System_RemoteDesktop`, `Win32_System_Diagnostics_Debug`, `Win32_System_Kernel`,
`Win32_Storage_Nvme`, `Win32_UI_Shell_Common`, `Wdk_Storage_FileSystem`. S1 merges before or beside A1. It adds the
modules `reg` and `setup`, the features it uses, spelled as here, and all arguments in `app.rs`, including the `--restore` that
A1 plans. Whichever merges second drops its double lines.

**Schema version 2**

```sql
-- one row per drive and day, and one more whenever state or errors change. NULL = the drive does not say.
CREATE TABLE disk_health(dev INTEGER NOT NULL, t INTEGER NOT NULL, state INTEGER NOT NULL, temp_c INTEGER, wear INTEGER,
  spare INTEGER, hours INTEGER, written INTEGER, errors INTEGER, PRIMARY KEY(dev,t)) WITHOUT ROWID;
-- hourly, kept forever: under 0.3 MB per volume and year. dev is a device row of kind 2 (DEV_VOLUME)
CREATE TABLE space(dev INTEGER NOT NULL, t INTEGER NOT NULL, free INTEGER NOT NULL, total INTEGER NOT NULL,
  PRIMARY KEY(dev,t)) WITHOUT ROWID;
```

**Shared state and messages** (A1). Health and space rows use A's `Shared::write_db` and `ask_db`; notices use `Notice::Say`.

```rust
pub const DEV_VOLUME: u8 = 2;                       // recorder.rs; key = volume GUID path, name = "C: Windows"
// Shared
pub settings: Mutex<HashMap<String, String>>,       // all of `meta` once the file is open, kept current by WriterMsg::Setting
pub paused: AtomicBool,
pub fn work(self: &Arc<Self>, id: u64, job: impl FnOnce() -> Reply + Send + 'static); // own thread; `id` from `Shared::new_id(owner)`, as in the phase 2 plan
pub const WM_SETTINGS: u32;                         // posted to the controller, passed on to the window: settings changed
Reply::System(system::Answer),                      // the only new variant; enum in section 3
SamplerCmd::Pause { watch: bool }, SamplerCmd::Unpause,   // arms that do nothing until S10
// db.rs
pub fn device_id(c: &Connection, kind: u8, key: &str, name: &str) -> Result<u32>;   // today's method, usable in a DbJob
pub fn clear_history(c: &Connection) -> Result<()>;
```
- A `DbJob` runs outside a transaction, because `VACUUM` needs that.
- `clear_history` empties `s1`, `m1`, `m5` and `space`, keeps apps, devices, events, disk health, rules and settings, then runs `VACUUM` and a log
  checkpoint, so the file really shrinks. Test: 100,000 rows go, the rest stays, the file is smaller, the next row is stored.
- `recorder::start` calls `system::disks::watch(shared)`, a stub until S6. `app::run` calls `setup::started` and `setup::ended` (S1).

**Window** (A2): icons `power`, `refresh`, `keyboard`, `database`, `lock`, `folder`, `thermometer`, `bolt`. Everything else S8 and S9
need is in its plan: owners 2 and 6, `Cmd`, `Dialog`, `Role::Check`, `kit.rs`, `scroll.rs`, `gfx::paragraph`.

**From the other plans**

| From | What | Used by |
|---|---|---|
| A | `block::remove_all()`, as planned in A5 | S11 |
| A | A4, at start, before it compares Windows with the `rule` table: if `setup::take_restored()` is true, empty the table. Otherwise priority rules come back after `--restore` | S11 |
| A | `Watch::tick` works from the process snapshot alone | S10 |
| A | `Cmd::Act(app, Verb::KillOne(key))` | S12 |
| B | `sensors::pawnio::remove() -> Result<Removal, String>`; notes "installed by us" with `reg` under `setup::STATE_KEY`, value `Driver` = 1, not in the database | S11 |
| B | Detectors "startup item" and "service or driver" call `system::startup::list()` and `system::services::list()` and do not read Windows themselves; all detectors and sensors stand still while `Shared::paused` | S4, S5, S10 |

**For A5, a security finding:** the registry folder for these rules (Image File Execution Options) gives full rights to
the *creator* of a subkey. If Windows records the signed-in user as owner, any normal program of that user could change
our rule and have its own program started, possibly as administrator. Every key we make there must get the explicit
rights `KEY_SDDL` (section 3) through `reg::create`.

## 2. Decisions this plan rests on

1. **The redirect lives only while Task Control runs.** Our key under Image File Execution Options is created as
   *volatile* (Windows drops it at restart) each time the program has started well, and removed at each orderly end: Exit,
   logoff, shutdown, update, uninstall. So a deleted, blocked or broken program leaves no redirect behind. After a crash
   the redirect stays and starts the program again, as spec section 10 says. After Exit, Ctrl+Shift+Esc opens Windows'
   own Task Manager.
   *What stays open:* the program is killed **and** its file is removed or blocked in the same Windows session. Then Task
   Manager does not open until the PC restarts or `restore-task-manager.reg` is run. Nothing of ours can run in that case.
2. **The original is opened with the debug flag.** `CreateProcessW` with `DEBUG_ONLY_THIS_PROCESS` ignores the redirect.
   The registry is not touched. [P1]
3. **Only the account that installs gets the scheduled task.** For any other account, the redirect opens Windows' own
   Task Manager. Installing with the password of another account is refused with a reason.
4. **Installation has no window of its own.** `--install` does the work, starts the installed copy with its window, and that
   window offers the Task Manager switch, ticked. The portable copy offers "Install" in Settings.
5. **Truth that must survive a lost database is in the registry:** `HKLM\SOFTWARE\Task Control`, writable by administrators
   only. Values: `Redirect`, `Driver`, `Restored` (all DWORD).
6. **Exit or a switch turned off never disables the scheduled task itself,** only its logon trigger. A normal start uses
   the task to get administrator rights without a prompt.

## 3. Files and interfaces

All engine functions block. They run through `Shared::work` or a thread of their own, never on the UI or sampler thread.
Threads that use COM call `CoInitializeEx` with `COINIT_MULTITHREADED`.

```rust
// reg.rs (S1). 64-bit view. Missing key or value: Ok(None).
pub const KEY_SDDL: &str = "O:BAD:P(A;OICI;KA;;;BA)(A;OICI;KA;;;SY)(A;OICI;KR;;;BU)";
#[derive(Clone, Copy)] pub enum Root { Machine, User }
pub fn text(r: Root, key: &str, name: &str) -> Result<Option<String>>;      // REG_EXPAND_SZ is not expanded
pub fn number(r: Root, key: &str, name: &str) -> Result<Option<u32>>;
pub fn bytes(r: Root, key: &str, name: &str) -> Result<Option<Vec<u8>>>;
pub fn create(r: Root, key: &str, volatile: bool) -> Result<bool /*new*/>;  // Machine: with KEY_SDDL
pub fn set_text(..., v: &str) -> Result<()>; pub fn set_number(..., v: u32) -> Result<()>; pub fn set_bytes(..., v: &[u8]) -> Result<()>;
pub fn values(r: Root, key: &str) -> Result<Vec<String>>; pub fn subkeys(r: Root, key: &str) -> Result<Vec<String>>;
pub fn delete_value(r: Root, key: &str, name: &str) -> Result<()>; pub fn delete_key(r: Root, key: &str) -> Result<()>; // missing is Ok

// setup.rs (S1, then S11)
pub const DIR: &str = r"C:\Program Files\Task Control";     pub const EXE: &str = r"C:\Program Files\Task Control\taskcontrol.exe";
pub const STATE_KEY: &str = r"SOFTWARE\Task Control";
pub fn installed() -> bool;                       // this process runs from EXE
pub fn install(quiet: bool) -> i32;               // exit codes: 0 done, 1 failed and undone, 2 refused, nothing changed
pub fn uninstall(quiet: bool) -> i32;             // S1: program, task, entry, link. S11: everything
pub fn restore(quiet: bool) -> i32;               // S1: calls block::remove_all, as A1 plans. S11: everything
pub fn started(shared: &Arc<Shared>);             // running copy, once it has the show event; own short thread
pub fn ended();                                   // first thing at every orderly end; under 50 ms
pub fn take_restored() -> bool;                   // reads and clears the value Restored

// setup/task.rs (S1)
pub struct State { pub at_logon: bool }
pub fn state() -> Result<Option<State>>;  pub fn register(at_logon: bool) -> Result<()>;
pub fn run() -> Result<()>;  pub fn remove() -> Result<()>;  pub(crate) fn service() -> Result<ITaskService>;

// setup/taskmgr.rs (S3)
#[derive(Clone, PartialEq, Debug)] pub enum Redirect { Off, On, NotInstalled, Other /*someone else's setting*/ }
pub fn state() -> Redirect;  pub fn set(on: bool) -> Result<(), String>;
pub fn started(shared: &Arc<Shared>);  pub fn ended();
pub fn open_original() -> Result<()>;  pub fn answer_redirect() -> i32;     // for `--taskmgr`

// system/mod.rs (base)
#[derive(Clone, PartialEq, Debug)] pub enum Answer { Startup(Result<Vec<startup::Item>, String>), Services(Result<Vec<services::Service>, String>),
  Locks(Result<locks::Found, String>), Picked(Option<PathBuf>), Done(Result<(), String>),
  Disks(Vec<disks::Stored>), Space(Vec<(i64, u64, u64)>) /*time, free, total*/ }

// system/startup.rs (S4)
#[derive(Clone, PartialEq, Eq, Hash, Debug)] pub enum Source { RunUser, RunMachine, RunMachine32, FolderUser, FolderCommon, Task, Store }
#[derive(Clone, PartialEq, Debug)] pub struct Item { pub source: Source, pub id: String, pub name: String, pub command: String,
  pub file: Option<PathBuf>, pub publisher: String, pub enabled: bool, pub locked: Option<&'static str> /*why it cannot be switched*/ }
pub fn list() -> Result<Vec<Item>>;  pub fn set(source: &Source, id: &str, on: bool) -> Result<()>;

// system/services.rs (S5)
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Run { Stopped, Starting, Running, Stopping, Paused }
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Care { Free, Warn(&'static str), Never(&'static str) }
#[derive(Clone, PartialEq, Debug)] pub struct Service { pub id: String, pub name: String, pub about: String, pub path: String, pub pid: u32,
  pub run: Run, pub start: u32 /*SERVICE_*_START*/, pub driver: bool, pub can_stop: bool, pub care: Care }
pub fn list() -> Result<Vec<Service>>;                                      // services and drivers
pub fn dependents(id: &str) -> Result<Vec<(String, String)>>;               // running ones, in the order to stop them
pub fn start(id: &str) -> Result<(), String>;  pub fn stop(id: &str, with_dependents: bool) -> Result<(), String>;

// system/disks.rs (S6)
pub const FAIL_PREDICTED: u32 = 1; pub const SPARE_LOW: u32 = 2; pub const UNRELIABLE: u32 = 4; pub const READ_ONLY: u32 = 8; pub const BACKUP_FAILED: u32 = 16;
#[derive(Clone, PartialEq, Debug, Default)] pub struct Health { pub state: u32, pub known: bool, pub temp_c: Option<i32>, pub wear: Option<u32> /*% used*/,
  pub spare: Option<u32>, pub hours: Option<u64>, pub written: Option<u64> /*bytes*/, pub errors: Option<u64> }
#[derive(Clone, PartialEq, Debug)] pub struct Stored { pub kind: u8, pub key: String, pub name: String, pub t: i64, pub health: Health }
pub fn read(index: u32) -> Result<Option<(String /*key*/, String /*name*/, Health)>>;   // None: no such drive, or asleep
pub fn watch(shared: Arc<Shared>);                                          // starts a thread that ends with the process
pub fn judge(prev: Option<&Health>, cur: &Health) -> Option<String>;        // pure: the text of the warning
pub fn latest(c: &Connection) -> Result<Vec<Stored>>;                       // for DbJobs; volumes have only a name and key
pub fn space(c: &Connection, key: &str, from: i64, to: i64) -> Result<Vec<(i64, u64, u64)>>;

// system/locks.rs (S7)
#[derive(Clone, PartialEq, Debug)] pub struct Holder { pub key: ProcKey, pub name: String, pub service: Option<String>, pub critical: bool }
#[derive(Clone, PartialEq, Debug)] pub struct Found { pub holders: Vec<Holder>, pub files: u32, pub complete: bool }
pub fn find(path: &Path) -> Result<Found, String>;
pub fn pick(folder: bool) -> Option<PathBuf>;  pub fn pick_child(folder: bool) -> i32;

// ui/keys.rs (S10)
#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub struct Chord { pub mods: u32 /*MOD_**/, pub vk: u16 }
pub fn load(s: &str) -> Option<Chord>;  pub fn save(c: Chord) -> String;  pub fn show(c: Chord) -> String;
pub fn allowed(c: Chord) -> Result<(), &'static str>;
```

**Command line** (S1 adds all of them to `app.rs`, calling the stubs): `--install`, `--uninstall`, `--restore`, each with
`--quiet`; `--taskmgr` (everything after it is ignored, never read); `--pick file|folder`; `--version`. They are handled
before the guard, the database and the UI. The first three get administrator rights through `single::relaunch`.

## 4. Tasks

### S1. Install, start at logon, basic uninstall
- **Files:** `src/setup.rs`, `src/setup/task.rs`, `src/reg.rs`, `src/app.rs`, `src/single.rs`, `.cargo/config.toml`.
  **Needs:** nothing but `main`. It may start before the base.
- **Steps**
  1. `.cargo/config.toml`: link argument `/DEPENDENTLOADFLAG:0x800`, so the program's own DLL imports come only from
     System32, also when it runs from a folder where others can write. [P2] First statement of `app::run`:
     `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` for those loaded later.
  2. `single.rs`: `Sd`, `describe_handle`, `Desc`, `Who` (new: `Users`), `wide`, `join_args`, `is_elevated`, `relaunch` and
     `signal` become `pub(crate)`. Behavior stays.
  3. No path from the environment, which any normal program of the user can change: only the constants of section 3,
     `GetSystemDirectoryW`, and `SHGetKnownFolderPath` for the start menu.
  4. `task::register` hands the scheduler one XML text:

     | Part | Value |
     |---|---|
     | Name, author, rights | `\Task Control`; `O:BAD:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;<user SID>)`, so the user's normal programs can run it but not change it |
     | Trigger | Logon of that user, `Enabled` = the setting. No delay |
     | Principal | That user's SID, `InteractiveToken`, `HighestAvailable` |
     | Action | `EXE`, **no arguments** and no `$(Arg0)`, so whoever runs the task cannot pass any; working folder `DIR` |
     | Settings | No time limit; runs on battery; `MultipleInstancesPolicy` `Parallel` (a second start only signals the first); priority 4 (the default, 7, is below normal); restart on failure after 1 minute, 3 times [P3] |

  5. `install`, in this order. Each step that changes something puts its undo on a list, and an error runs the list
     backwards.

     | | Step | Undo |
     |---|---|---|
     | a | Refuse if: not elevated; the token's user is not the user of the session (`WTSQuerySessionInformationW`); `--data` was given; an installed version is newer | – |
     | b | Create `DIR` with `O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)`. If it exists, open it without following links and refuse it unless owner and rights are exactly these. Keep the handle, without delete sharing, to the end | Remove if new and empty |
     | c | Open our own file without write or delete sharing. Check that it is the file this process runs from: `GetFinalPathNameByHandleW` of the handle equals `GetMappedFileNameW` of our module. [P4] Copy the bytes into `taskcontrol.new.exe` and flush. Not `CopyFile`, which would copy the "from the internet" mark too | Delete it |
     | d | Run `taskcontrol.new.exe --version` for at most 10 s. Anything but exit code 0 and our version means Windows or a virus scanner blocks it: stop and say so | – |
     | e | If `EXE` exists, copy it to `taskcontrol.old.exe` | Delete it |
     | f | Close running copies: post `WM_CLOSE` to every window of class `TaskControl.Controller`, wait 10 s for the processes to end. Then end those whose image is `EXE`, in any session. One from another folder that stays: refuse | Start the old copy with `task::run` |
     | g | `MoveFileExW(new, EXE, REPLACE_EXISTING \| WRITE_THROUGH)`, tried for 5 s. One step on NTFS, so `EXE` is never missing | Move `old` back the same way |
     | h | `task::register`, keeping the present logon setting on an update | Register the old state, or remove |
     | i | Entry in Installed apps (`...\Uninstall\Task Control`: name, version, icon, folder, size, `UninstallString`, `QuietUninstallString`, no change or repair); start menu link; `restore-task-manager.reg` in `DIR` | Remove if new |
     | j | `task::run`, wait 15 s for the show event, signal it | – |

     If j fails, everything is undone and the old copy is started. At the end `old` is deleted; a leftover is deleted by the
     next install. A power cut at any point leaves either the old or the new program complete under `EXE`.
  6. **Normal start of the installed copy:** `single::start`, not elevated, no copy answers, `installed()` and no
     arguments: `task::run`, wait 10 s for the show event, signal it. If that fails, the present admin prompt.
  7. `uninstall` in this task: close copies (5f), task, start menu link, `DIR`, entry. The history stays. A running program cannot
     delete its own file: as the last step start `%System32%\cmd.exe` (full path) without a window, which tries for 20 s to
     delete exactly the files of step 5 and then `DIR`, not recursively. No delete at restart: it would hit a new installation.
  8. `started` and `ended` call the functions of `taskmgr.rs`; `app::run` calls them after the guard and at the start of the
     `stop` closure, which runs exactly once at every orderly end.
  9. Result as a message box, or only the exit code with `--quiet`.
- **Edge cases:** installing from the installed copy says it is installed already; a portable copy with another `--data`
  folder is not touched; the installed file is open in a virus scanner (retry in g); the scheduler service is off
  (refused at h, undone).
- **Tests.** All names come from one struct `Place`, so tests use `C:\Program Files\Task Control Test`, `\Task Control Test` and so on.
  1. Pure: the XML holds no arguments and no `$(`; the version comparison; the undo list runs backwards.
  2. `admin_install_update_remove`: install, install again over a running copy, uninstall; nothing is left.
  3. `admin_install_fails_at`: for each step a to j a planted error leaves the old file's bytes, task and entry as before.
  4. `admin_folder_refused`: `DIR` as a link, and with an extra right for Users.
  5. `admin_user_cannot_change`: with the restricted child process of `single.rs`: writing, renaming and creating a DLL in
     `DIR`, and changing or deleting the task are refused; running it works. [P5]
  6. P2 and P3.
- **Proof:** tests in CI. By the user: install, sign out and in: tray icon without a prompt; Exit, start from the start menu:
  window without a prompt.
- **Commit:** `feat: install and start at logon without a prompt`

### S2. Program icon and version details
- **Files:** `build.rs`, `assets/app.ico`, `assets/app.rc`, `assets/app.res`, `tools/app-res.ps1`. **Needs:** nothing.
- **Steps:** the script draws the present tray icon in 16, 20, 24, 32, 48 and 256 px and runs the SDK's `rc.exe` (on this PC).
  `app.res` is committed, so neither CI nor a build needs the script. `build.rs` only prints `rustc-link-arg-bins` with
  the full path of `app.res` and `rerun-if-changed` for it. Version details: name, version, description "Task Control". No manifest.
- **Tests:** the version in `app.rc` equals `CARGO_PKG_VERSION`. **Proof:** file properties and Explorer show both; the
  program stays under 5 MB.
- **Commit:** `feat: add program icon and version details`

### S3. Task Manager redirect
- **Files:** `src/setup/taskmgr.rs`. **Needs:** S1. **P1 and P6 first; the rest is written only after they hold.**
- **Steps**
  1. Key `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe`, created volatile with
     `KEY_SDDL`, value `Debugger` = `"<EXE>" --taskmgr`. If the key exists: with our value, it is ours. Empty, it is
     deleted and made again as volatile. Anything else is `Other`: refused, never overwritten. A key with `UseFilter` or
     with sub keys is always `Other`, also with our value in it: there the values count for some paths only.
  2. `set(true)` only if `installed()`: stores `Redirect` = 1, then creates the key and reads it back. `set(false)` stores 0 and
     deletes the key only if it is ours.
  3. `started`: if `Redirect` is 1, create the key. If it is `Other`, notify. `ended`: if the key we made is gone, someone
     removed it: store `Redirect` = 2, which means off, and tell the user once at the next start. It is not put back. Else delete it. Settings shows the real state each time it opens.
  4. `open_original`: `<system folder>\Taskmgr.exe` by full path, `CreateProcessW` with `DEBUG_ONLY_THIS_PROCESS`, then
     `DebugSetProcessKillOnExit(false)` and `DebugActiveProcessStop` on the same thread. No administrator prompt is needed: the file is marked `asInvoker` on
     this PC, so a normal program can start it. A start that fails with `ERROR_SHARING_VIOLATION` is tried again for up
     to 3 s: an antivirus program may hold the file for a moment.
  5. `answer_redirect`, small and without database, settings or drawing:
     1. If the mutex `Local\TaskControl.Original` exists, go to step 5 (Task Manager may start itself a second time as
        administrator, which would land here again). In safe mode too: it is for repairs, and `started` makes no key there.
     2. `signal` the show event. If that works, wait 4 s for a visible main window of ours that answers
        (`IsHungAppWindow`). Seen: done.
     3. No copy: `task::run`, wait 8 s for the event, signal, then as in 2.
     4. Standard users and other accounts have no right to the task. That fails at once and goes to 5.
     5. Hold the mutex for 15 s and call `open_original`. If that fails, a message box names
        `C:\Program Files\Task Control\restore-task-manager.reg`.
  6. It never becomes the running copy, also when Windows starts it as administrator, and never uses the path it was given.
  7. Antivirus programs (Kaspersky, Malwarebytes) may report the `Debugger` value. `Redirect::note()` is the line beside the
     switch for each `state()`; the settings screen shows it always, so the one for `Off` is read before switching on. Our
     own shortcut works without the redirect.
  8. `--restore` and `--uninstall` call `set(false)` first: after a crash the key is still there until a restart.
  9. "Open Windows Task Manager" in Settings and in the tray menu (S9, S10) calls `open_original` through `Shared::work`.
- **Edge cases:** a hanging or crashing copy (5.2, 5.3); Explorer is not running, where the user needs the original to start it
  again (button in Settings); another tool, such as Process Explorer, holds the setting (`Other`); safe mode has no volatile key, so
  Windows' own opens.
- **Tests:** pure: recognizing our value, with quotes and case. `admin_redirect_round_trip` with the made-up name
  `taskcontrol-test-target.exe`: on, start the target, our stand-in runs; `open_original` with that name starts the real
  target and ends; the key is volatile, a restricted child cannot write it, `Other` is left alone.
- **Proof, by the user, about 5 minutes:** Ctrl+Shift+Esc, Ctrl+Alt+Del, right click on the taskbar, Win+X, Win+R `taskmgr`, a
  double click on the file: which copy opens and with which rights. [P7] Repeat after Exit, after ending the program with
  Task Manager, and with `EXE` renamed after an Exit: each time a task manager opens.
- **Commit:** `feat: stand in for Task Manager`

### S4. Startup apps engine
- **Files:** `src/system/startup.rs`. **Needs:** base, `reg.rs`, `task::service`.
- **What is covered**

  | Source | Read from | On/off record |
  |---|---|---|
  | `RunUser`, `RunMachine` | `Software\Microsoft\Windows\CurrentVersion\Run` in HKCU, HKLM | `...\Explorer\StartupApproved\Run` in the same root |
  | `RunMachine32` | `SOFTWARE\WOW6432Node\...\Run` in HKLM | HKLM `...\StartupApproved\Run32` |
  | `FolderUser`, `FolderCommon` | The two startup folders (known folder IDs), links resolved, `desktop.ini` left out | `...\StartupApproved\StartupFolder`, HKCU and HKLM, by file name |
  | `Task` | Tasks with a logon trigger, outside `\Microsoft\`, without our own | The task's own `Enabled` |
  | `Store` | `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData\<package>\<id>` with a value `State`. Name: `DisplayName` under `...\AppModel\Repository\Packages`, through `SHLoadIndirectString` | `State`: 2 on, 1 off by the user, 0 off, 3 and 4 fixed by policy (locked) |

- **Steps**
  1. The record is 12 bytes. An odd first byte is off, an even one or no record is on. This PC has 02, 03 and 07. Off is
     written as `03 00 00 00` plus the present time as FILETIME, on as 02 and eleven zeros; 06 and 07 keep their 4. Read
     back after writing.
  2. Only entries that exist are listed. Windows keeps records of removed ones (this PC has 9 records for 4 entries).
  3. Store: on writes 2, off writes 1 and `LastDisabledTime` in Unix seconds. [P8]
  4. Command to file: quotes; no quotes with spaces (longest prefix that is a file); `%VARIABLES%`; `rundll32 file,entry`
     gives the DLL. Name and publisher from `apps::resolve_info`.
  5. One unreadable entry or source does not hide the others.
- **Not covered, said in the screen's help line:** RunOnce, policies, services, Winlogon and other hidden places.
- **Tests:** pure: record round trip for 02, 03, 06, 07 and none; command to file, 8 forms. Live: `list` finds every value of
  the Run keys. `admin_startup_switch`: a test value `TaskControl.Test` in HKCU and HKLM Run and a test task go off and on; all removed.
- **Proof:** the list has the same on/off state as Task Manager's Startup page; one switched here shows there, and back.
- **Commit:** `feat: add startup apps engine`

### S5. Services engine
- **Files:** `src/system/services.rs`. **Needs:** base.
- **Steps**
  1. `list`: `EnumServicesStatusExW` for `SERVICE_WIN32` and `SERVICE_DRIVER`, then configuration and description with
     query rights only. One that refuses still appears with what is known. Target: under 300 ms for about 700 entries.
  2. `Never`: `RpcSs, RpcEptMapper, DcomLaunch, LSM, BrokerInfrastructure, SystemEventsBroker, CoreMessagingRegistrar, Power,
     PlugPlay, ProfSvc, UserManager, SamSs, gpsvc, Schedule, EventLog, StateRepository, CryptSvc, TrustedInstaller, BFE,
     mpssvc, WinDefend, WdNisSvc, Sense, SecurityHealthService, wscsvc`; every service with `LaunchProtected` (12 here); all
     drivers. The reason is part of the value.
  3. `Warn`, asks first: `Dhcp, Dnscache, NlaSvc, nsi, WlanSvc, LanmanWorkstation, LanmanServer, Winmgmt, Appinfo, AudioSrv,
     AudioEndpointBuilder, Themes, FontCache, WpnService, TermService, Spooler, wuauserv, BITS, VSS`, and every other
     service whose file is signed as part of Windows (in `System32`). Per-user services are compared by the name before `_`.
  4. `stop`: checks `care` and `can_stop` again in the engine, then running dependents. Without `with_dependents` it returns their
     names. A dependent that is `Never` refuses the whole action before anything is stopped. Then `ControlServiceExW` with a planned
     reason and a look at the state every 250 ms, for 30 s at most: "still stopping" is an answer, not an error.
  5. `start`: `StartServiceW`, same wait. A disabled service: say so, do not change its start type.
  6. `ControlServiceExW` and `StartServiceW` can themselves block for about 30 s. So each action has its own thread and its own
     manager handle, and there is one action per service at a time.
- **Tests:** pure: every name in the two lists is checked without case, `CDPUserSvc_1a2b` matches its base; order of
  dependents. Live: `list` has `RpcSs` as `Never`. `admin_service_start_stop`: a test service made from the test program,
  with a dependent, and one that never answers a stop: result after 30 s while `list` still works. All are deleted.
- **Commit:** `feat: add services engine`

### S6. Disk health, free space and the event
- **Files:** `src/system/disks.rs`. **Needs:** base, `events::record`.
- **Steps**
  1. `identity` in `sample/disk.rs` (this one word is S6's change there) becomes `pub(crate)`, so a drive has the same key here and in the history.
  2. NVMe: `IOCTL_STORAGE_QUERY_PROPERTY`, `StorageDeviceProtocolSpecificProperty`, log page 2. Temperature is in Kelvin;
     `errors` is `MediaErrors` only (the error log count rises on harmless commands). Warning bits 0, 2, 3, 4 map to the
     constants; bit 1, temperature, belongs to phase 4's event.
  3. SATA: `IOCTL_STORAGE_PREDICT_FAILURE`; `SMART_RCV_DRIVE_DATA` for attributes 5, 187, 197, 198 (low 32 bits, added up),
     9 (hours) and 194 (temperature); `StorageDeviceEnduranceProperty` for wear. [P9] What a drive does not report stays `None`, and one that reports
     nothing has `known = false` and the text "This drive does not report its health".
  4. Never wake a sleeping hard disk: `GetDevicePowerState` first. Asleep: the last stored values with their date.
  5. `watch`: a low-priority thread. One minute after start and then hourly: health of each drive and free space of
     each fixed volume. Each drive is read on a helper thread with a 20 s limit; one that hangs is left out until it answers.
     Nothing while paused.
  6. One `write_db` job per round: reads the drive's last row, calls `judge`, stores the row if the day, state or errors
     changed. With a warning: `events::record` and `Notice::Say` after the row is stored.
  7. `judge`: a state bit that was not set before, or `errors` above the last row. The first reading of a drive is silent for
     `errors` but not for a state bit: a failing drive must be named at once.
- **Tests:** pure: decoding of made-up NVMe and SATA buffers, short buffers give `None`; `judge`: new bit, same bit, rise, fall, unknown to
  known, first reading. Database: two equal readings on a day give one row. `pc_disk_health`: prints all drives of
  this PC (two SATA SSDs, one hard disk, three NVMe), compared with CrystalDiskInfo or `Get-StorageReliabilityCounter`.
- **Commit:** `feat: add disk health, free space history and warning`

### S7. File locks
- **Files:** `src/system/locks.rs`. **Needs:** base.
- **Steps**
  1. A file: `RmStartSession`, `RmRegisterResources`, `RmGetList` (grow and repeat on `ERROR_MORE_DATA`), always `RmEndSession`.
     The process start time it returns is `ProcKey::start`, so ending one goes through the usual identity check.
  2. A folder: the Restart Manager takes only files. So register the files below it, in blocks of 500, without following links,
     up to 20,000 files or 10 s; then `complete = false` and the screen says how many were checked. Also ask for the folder itself with
     `FileProcessIdsUsingFileInformation`, which shows a program that only has it open or works in it. [P10]
  3. `pick`: starts our own program with `--pick`, which shows the Windows dialog and prints the path to a pipe. The dialog loads
     tens of MB and other programs' extensions, which must stay out of the recorder. Path from the pipe is used only for `find`.
  4. Errors as sentences: not found; no access; a network path ("only programs on this PC are shown").
- **What it cannot see, in the help line:** Windows itself and drivers (such as a mounted image or a virus scanner),
  other PCs that use a shared file, programs inside WSL or a virtual machine. Nobody found does not prove the file is free.
- **Tests:** a file held by a child process is found with the right `ProcKey`; a DLL loaded by it; a free file gives none; a
  folder with the file two levels down; a link loop ends; after 100 calls no session is left (the limit is 64 per user).
- **Commit:** `feat: add file lock finder`

### S8. System screen
- **Files:** `src/ui/system.rs`. **Needs:** A2; made-up data until S12.
- **Steps**
  1. Four tabs as on Monitor: Startup, Services, Disks, File locks. Rows, switches, cards and scrolling come from `kit.rs` and
     `scroll.rs`, icons from `AppIcons`, the search rule from `list::filter`.
  2. Startup: icon, name, publisher, source in gray, switch. Off first or on first by sort. A locked one is gray with its reason.
  3. Services: name, state, start type, Start or Stop button; description when selected. Drivers behind a filter. `Never` is gray
     with its reason, `Warn` and dependents ask in a dialog. A note says that a stopped service starts again with Windows. While an
     action runs the row shows "Stopping" and stays usable.
  4. Disks: one card per drive with state in words, temperature, wear, hours, written, errors; then each volume with a used/total bar and
     the free space graph (30 days, 1 year, all) through `ui/graph.rs`. Unknown is "not reported", never 0.
  5. File locks: text box for a path, "Choose file", "Choose folder", the holders with "End".
  6. Lists load when the tab opens, on F5 and after an action. No timer. Every action goes through `Shared::work` and shows the real result. An answer for a tab that is
     no longer open is dropped, as on Monitor.
- **Tests:** pure: filter, sort and button state per `Care` and `Run`; a late answer changes nothing. Pictures of the four tabs in both themes at 100% and
  150%, with empty, loading and failed states. All controls reachable by keyboard and named for screen readers.
- **Commit:** `feat: add system screen`

### S9. Settings panel and history clear
- **Files:** `src/ui/settings.rs`. **Needs:** A2; `ui/keys.rs` signatures.
- **Rows, in this order.** "Listed": the owner reads the key. This task draws all rows; those
  of A and B are marked so that keys and defaults are agreed.

  | Row | Key or call | Values, default | Owner |
  |---|---|---|---|
  | Start with Windows; in a portable copy "Install" | `task::register`, `--install` | on | S1 |
  | Replace Task Manager | `taskmgr::set` | off; offered ticked after installing | S3 |
  | Theme, accent | `theme`, `accent_light`, `accent_dark` | exist | phase 1 |
  | Visible tabs | `tabs_hidden` | comma list, empty; one tab always stays | S12 |
  | Shortcuts | `hotkey_show`, `hotkey_pause` | Win+Ctrl+A, none | S10 |
  | Ask before ending, before disabling an app | `confirm_kill`, `confirm_disable` | on | listed, A |
  | CPU temperature driver | `cpu_temp` | off; asks first; shows why it is unavailable | listed, B |
  | Temperature unit | `temp_unit` | `c`, `f`; `c` | listed, B |
  | Critical temperature of CPU, GPU, disks | `temp_max_cpu`, `temp_max_gpu`, `temp_max_disk` | °C, 40 to 120; B sets the defaults | listed, B |
  | Electricity price and currency | `price_kwh`, `currency` | decimal text, empty = only kWh | listed, B |
  | Power supply efficiency | `psu_efficiency` | 50 to 100, 90 | listed, B |
  | Wall meter reading | `wall_watts` | watts, empty | listed, B |
  | Pause: keep app rules active | `pause_rules` | on | S10 |
  | Pause now | `Shared::paused` | – | S10 |
  | History size, clear | `db::clear_history` through `ask_db` | asks first | S9 |
| Open Windows Task Manager; Exit; About | `taskmgr::open_original`; `WM_CLOSE` to the controller | – | S9 |

  If B's plan has other key names, they win and this table is corrected before S9 starts.
- **Steps**
  1. A row has an icon, bold title, control at the right, gray text and a divider (`settings-light.jpg`). Everything in today's cog menu moves here,
     because with A2 the cog opens this panel directly. Theme and accent use the window's own actions.
  2. Numbers are checked on Enter and on leaving the box, both decimal signs are accepted, a wrong one goes back with a reason. Stored numbers
     use a point.
  3. Settings that change Windows go through `Shared::work`. The switch shows the state read back afterwards, not the wish.
  4. Shortcut row: "Press the new keys", Esc ends it. `keys::allowed` and a trial by S10 decide.
  5. After clearing, the live ring is emptied too. Rows wait in the writer's channel meanwhile.
- **Tests:** pure: number checks; every row writes its key and shows a value it did not write.
  Pictures as in S8.
- **Commit:** `feat: add settings panel and history clear`

### S10. Pause and custom shortcuts
- **Files:** `src/ui/mod.rs`, `src/ui/keys.rs`, `src/sample/mod.rs`. **Needs:** A2, A4, and B's hooks in
  `sample/mod.rs`. Later than the base on purpose, as a pull request of its own.
- **Steps**
  1. Pause from the tray menu, Settings or its shortcut: closes the window, sets `paused`, sends `Pause`. Opening the window
     by any means ends it. The tray text says "Paused". The tray menu also gets
     "Open Windows Task Manager". It does not survive a restart of the program.
  2. Sampler: sleep and pause are two separate reasons to stand still, so waking the PC does not end a pause. `Pause` also ends the trace
     session (`net.trace.take()`) and the GPU probe's work; `Unpause` acts like `Resume`: full row, no invented values for the gap.
  3. `watch` (setting `pause_rules`): once per second only the process snapshot and `Watch::tick`; no rows, trace, GPU or disk reads. Under 0.1% CPU.
  4. Shortcuts are read from `Shared::settings` on `WM_SETTINGS`; until then the default counts. A new one is registered under a second
     ID before the old one is released, so a refused one changes nothing. While Settings waits for keys, ours are released.
  5. `allowed`: at least two of Ctrl, Alt, Shift, Win plus a key, or one of Ctrl, Alt, Win plus F1 to F11. Not F12 (Windows keeps it for debuggers), not Alt+F4.
     Ctrl+Alt+letter gives the hint that some keyboards type characters with it.
- **Tests:** pure: `keys` round trip and 12 cases of `allowed`; the order pause, sleep, wake stays paused, and sleep, unpause, wake records. `admin_pause_stops_trace`: during a
  pause `logman query -ets` has no `TaskControl-Kernel` and no row is stored; afterwards rows go on and the graph shows a gap.
- **Commit:** `feat: add pause and custom shortcuts`

### S11. Complete uninstall and `--restore`
- **Files:** `src/setup.rs`. **Needs:** S1, S3, A4, A5, B's `pawnio::remove`.
- **Order of `uninstall`.** Every step may be repeated; "already gone" is success.

  | | Step | If it fails |
  |---|---|---|
  | 1 | Ask: remove, and keep the history? (`--quiet` keeps it) | – |
  | 2 | Redirect off and checked | **Stop. Nothing else is touched** |
  | 3 | Close all copies (S1, 5f). This also lets suspended apps run again (A4) | Stop, start the program again |
  | 4 | Disable rules, then firewall rules | Go on, but keep the program and its entry |
  | 5 | CPU temperature driver, under the conditions of spec section 4 | Go on, but keep the program and its entry; "needs a restart" counts as done |
  | 6 | Scheduled task, start menu link | Go on, but keep the program and its entry |
  | 7 | History, if chosen: only our file names in `DATA_DIR`, then the folder if it is empty | Name the folder, go on |
  | 8 | Only if 4 to 6 all worked: `HKLM\SOFTWARE\Task Control`, program files, entry in Installed apps | Name what is left |

  The message lists each step that failed and says that uninstall can be run again. Startup apps that were switched off stay off: they are Windows settings, and
  the message says so.
- **`--restore`:** steps 2, 3 and 4, each also when the one before failed, and the value `Restored` = 1, so that the next start empties the `rule` table.
  It replaces A1's simple form and, unlike that one, closes running copies, because a running copy would go on applying priorities.
  Needs no database, no window and no installation. Prints and shows each result. Exit code 1 if anything is left.
- **Tests:** pure: the step runner with planted errors, one per row. `admin_uninstall_all` with test names and stand-ins for A's and B's calls, also with a damaged and a
  missing database; `admin_restore_from_portable_copy`.
- **Commit:** `feat: complete uninstall and add restore`

### S12. Wiring
- **Files:** `src/ui/system.rs`, `src/ui/settings.rs`, `src/ui/window.rs` (the offer), `src/ui/monitor.rs` (hidden tabs). **Needs:** all above, and B's tabs on
  Monitor merged.
- **Steps:** real engines behind the screens; "End" in file locks as `Verb::KillOne`, with the app from `Live::procs` (a holder that is not there any more: read again); hidden tabs on Monitor (the open one moves to the first
  visible); the offer after installing, once: "Use Task Control when Task Manager is opened", ticked, with "Done".
- **Proof:** every action once by hand on a harmless item; budget script. **Commit:** `feat: connect system screen and settings`

### S13. Phase gate
1. All tests; the user runs section 7 once. `tools\budget.ps1`, exit 0, for the installed copy too (both scripts get `-Exe`).
2. `tools\soak.ps1 -Minutes 1440`, with `-NoWindow` while the user works. Exit 0.
3. `tools\shots.ps1` with the System tabs and Settings.
4. On this PC: install, update over the running copy, sign out and in, restart, uninstall with and without history.
5. README: install, uninstall, `--restore`, what to do if Task Manager does not open (writer). Results go into spec sections 16 and 17.
- **Commit:** `docs: record phase 5 measurements`

## 5. What can run in parallel

| Wave | Tasks | Waits for |
|---|---|---|
| 1, beside A1 | S1, S2 | Nothing. S1 is usable alone: the user gets the start at logon now |
| 2, beside A2 | S3, S4, S5, S6, S7 | A1; S3 and S4 also S1. Five agents, no shared file |
| 3 | S8, S9 | A2 |
| 4 | S10, S11 | A4, A5, B's hooks and driver |
| 5 | S12, then S13 | All |

S4 and S5 should go first in wave 2, because B's detectors for startup items and services use them.

## 6. To prove

| | Question | Smallest test | If not |
|---|---|---|---|
| P1 | The debug flag ignores the redirect, and the program runs on after it is let go | Test name with a `Debugger` value, CI | Spec's way: remove the key for a moment, open, put it back, with the undo done by the elevated copy only |
| P2 | `/DEPENDENTLOADFLAG` keeps a DLL beside the program from loading | Broken `dwmapi.dll` beside a copy; `--version` still works | Installed copy is safe by its folder. For `--install` from elsewhere: refuse if the folder holds any DLL |
| P3 | The scheduler restarts after a crash code, not only after a failed start | Test task that writes a line and exits with 3; two lines after 70 s | The panic hook and `SetUnhandledExceptionFilter` start `EXE --after-crash <pid>`, which waits for that process to end; at most 3 in 10 minutes, counted in `crash.log` |
| P4 | `GetMappedFileNameW` follows a rename of the running file | Rename a running copy, compare | Leave the check out: the trust given at the admin prompt already covers this file |
| P5 | A normal program may run the task with the rights given, and cannot stop or change it | Restricted child, CI | Keep the admin prompt for hand starts; the logon start is not affected |
| P6 | A volatile key works for the redirect and is gone after a restart | Create, start the target; look after a restart (user) | Normal key, removed by `ended`, plus a second task as SYSTEM at each logon that deletes it if `EXE` is missing (`cmd` and `reg` from System32) |
| P7 | Which ways of opening Task Manager the redirect covers | The user's list in S3 | List the others in Settings |
| P8 | Task Manager shows a change of `State` for Store apps | Switch one, look, switch back | Store apps are shown, with a button that opens Windows' Startup settings |
| P9 | SATA drives here report wear through the endurance property | Ignored test in S6 | "Not reported" |
| P10 | The process list query works for folders | Child whose working folder it is, CI | Files only, and the help line says so |
| P11 | Defender accepts the redirect and the unsigned installed program | P6 on this PC, look at protection history | Tell the user what was blocked. No exclusion is ever added by us |
| P12 | Smart App Control (off here) blocks unsigned programs | Not testable here | S1 step d catches it and says so |

## 7. Tests that need administrator rights or change Windows

All are `#[ignore]`d, use test names only and clean up, also after a failure. `admin_*` runs in CI, whose machine is thrown away, and once more on this PC
in S13. For the user, from an administrator prompt: `cargo test --release --lib pc_ -- --ignored --test-threads=1 --nocapture`, here only
`pc_disk_health`, which changes nothing.

| Test | Changes for a moment |
|---|---|
| `admin_install_update_remove`, `admin_install_fails_at`, `admin_folder_refused`, `admin_user_cannot_change` | Folder `Task Control Test` in Program Files, one task, one entry in Installed apps, one start menu link |
| `admin_task_restarts` (P3) | One task |
| `admin_redirect_round_trip` (P1) | One key for `taskcontrol-test-target.exe`. Never for `taskmgr.exe` |
| `admin_startup_switch` | Test values in both Run keys, one task |
| `admin_service_start_stop` | Three test services |
| `admin_uninstall_all`, `admin_restore_from_portable_copy` | As the first row |
| `admin_pause_stops_trace` | Our own trace session |

By hand, not automated: everything with the real `taskmgr.exe`, Ctrl+Alt+Del, sign-out and restart.

## 8. Where this plan differs from the spec

| Spec | Here | Why |
|---|---|---|
| Section 10: the redirect stays until it is switched off | It exists only while the program runs or after a crash | The PC keeps a task manager if our program is gone |
| Section 10: Settings adds a permanent value and checks it at start | Set again at each start; a removal while running is respected and reported | Follows from the above |
| Section 10: "Open Windows Task Manager" is in the cog menu | A row in Settings, which the cog opens, and in the tray menu | A2 has no cog menu any more |
| Section 10: the switch is offered "at the end of installation" | Offered in the window that opens after it | No separate installer window |
| Section 11: order redirect, rules, firewall, task, driver, program | Copies are closed after the redirect; the driver comes before the task | A running copy would hold the files and could set things again |
| Section 12: pause until the window is opened | Also ends when the program or the PC restarts | A forgotten pause must not cost weeks of history |
| Section 7: "shortcuts" | Two: show the window, pause | Nothing else is asked for |

## 9. Open questions for the user

1. After Exit, Ctrl+Shift+Esc opens Windows' own Task Manager instead of starting Task Control again. Is that right?
2. Is the drawn tray icon good enough as the program icon until there is a logo?
3. Clearing the history keeps events and disk health; events are cleared on their own screen. Is that right?
