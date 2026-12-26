# Task Control: design

Status: design approved in chat on 2026-12-26, then extended after research. All eight advanced features in section 18 were approved the same day.
UI measurements: [ui-notes.md](../../ui-notes.md).

## 1. Goal

A very light Windows 11 task manager with permanent history, written in Rust. It follows the layout and
behavior of AppControl 2.0, without its online services, licensing and multi-process overhead, and it can
take over from Windows Task Manager.

Budgets, measured on the owner's PC (Ryzen 9 9900X, RTX 5080, about 345 processes):

| | Budget | AppControl, one reading |
|---|---|---|
| Private memory, tray only | under 15 MB | not measured |
| Private memory, window open | under 40 MB | about 328 MB |
| CPU, whole processor | under 0.5% | about 2.3% |
| Installed size | about 5 MB, not counting the carried driver files (about 3.4 MB, section 4) | 78 MB |

Each build phase ends by measuring these. A missed budget is reported and fixed before the next phase.

## 2. Scope

**In:** live and historical CPU, memory, disk, GPU, VRAM, network, process count, temperature and power;
electricity cost; app list and details; kill, disable, block network, CPU priority, suspend; events;
slowdown finder; crash and restart log; startup apps; services; disk health; file lock finder; themes and
accent colors; custom shortcuts; pause; Task Manager replacement; the eight
advanced features in section 18.

**Out:** remote PCs, AI/MCP, online insights and threat checks, licensing, auto-update, other languages,
mascot, external widgets, drag-and-drop customization, custom alert popups, Do Not Disturb, first network
connection event, disabling or blocking a whole publisher, tray gauges, graph pins, idle shading,
Admin Lock, command line view, process tree, battery monitoring.

The app makes no network requests.

## 3. Structure

One executable, one long-running process and no service. It needs nothing else installed: no runtime, no
separate download, no second installer. We write no driver, but the program carries one third-party driver
(see section 4).

- A scheduled task starts it at logon with highest privileges, so there is no admin prompt each time.
- It records from the tray. The window and its graphics resources are created on open and freed on close.
- Starting it again only signals the running copy to show its window. The signal is a named event that
  normal-privilege programs may set but that carries no data, so it cannot be used to issue commands.
- Nothing is recorded before logon or after logoff.

**Threads:** UI, sampler (once per second), ETW consumer, database writer.

**Dependencies:** `windows` and `rusqlite` with bundled SQLite. Anything more needs a reason in the plan.

| Module | Job |
|---|---|
| `sample` | One system and per-process snapshot per second |
| `etw` | Process starts and stops, network bytes per process |
| `sensors` | Temperatures, watts, disk health |
| `apps` | Turns processes into apps: name, icon, publisher, signature, hash |
| `db` | Storage, rollup, range queries |
| `rules` | Disable, block network, priority |
| `events` | Detectors that write events |
| `system` | Startup apps, services, file locks |
| `ui` | Window, drawing, input, screens |
| `setup` | Install, uninstall, Task Manager redirect |

**Locations**

- Source, builds and docs: `Z:\Claude\Task Control`.
- Installed program: `C:\Program Files\Task Control`.
- Database and settings: `C:\ProgramData\Task Control`, readable and writable by administrators only,
  since it holds a history of what was used and when.

The installed copy must not run from the Z: folder: every signed-in program can write there, so it could
replace a program that runs as administrator. For the same reason, NVIDIA libraries are loaded only by full
path from their protected install folder. The PawnIO driver files are carried inside the program, and their
signature and hash are checked before use.

## 4. Data sources

| Data | Source |
|---|---|
| CPU, memory, process count, per-process CPU, memory and disk | `NtQuerySystemInformation` |
| GPU use and VRAM, total and per process | `D3DKMTQueryStatistics` |
| Network per process, process start and stop | ETW kernel providers |
| CPU watts | Windows Energy Meter counter (`RAPL_Package0_PKG`), confirmed working on this PC |
| GPU temperature | Windows itself: `D3DKMTQueryAdapterInfo` with `KMTQAITYPE_ADAPTERPERFDATA`. Needs no vendor library if the graphics driver reports it. Not yet tested on this PC |
| GPU watts | NVIDIA's NVML, which comes with the NVIDIA graphics driver. Without it, the percent of the power limit that Windows reports is shown instead of watts |
| CPU temperature | The PawnIO driver and its official signed AMD module, carried inside Task Control |
| Disk temperature and health | Storage IOCTLs |
| Camera, microphone and location use | Windows consent store in the registry |

A missing source hides its tab or value. It never shows zero in place of "unknown".

**CPU temperature driver.** Windows gives no usable CPU temperature to normal programs; it takes a kernel
driver. 64-bit Windows only loads drivers signed by Microsoft, which a private project cannot get for its own
driver. So Task Control carries the official, unmodified, signed PawnIO files.

- **Setup:** Task Control sets the driver up itself the first time CPU temperature is turned on, after one
  question that says a driver will be installed.
- **Removal:** removing Task Control removes the driver too, if Task Control installed it and no other program
  needs it. A copy that was there before is used and left alone.
- **Refused or blocked:** if the user says no, or the driver is blocked, CPU temperature is unavailable,
  Settings says why, and everything else works.
- **License:** PawnIO is GPL 2 or later, with an exception for programs that talk to it only through device IO
  control. Its modules are LGPL 2.1. Whoever passes Task Control on to others must include those licenses and
  offer the matching source. This is checked in full in phase 4, before release.

**An app** is a group of processes with the same executable path. Its name and publisher come from the
file's version info and its digital signature. Signature results are cached by path, size and modified time.

## 5. Power and cost

- **CPU and GPU:** measured.
- **RAM, disks, motherboard and fans:** estimated from part type and activity, shown with "~".
- **Power supply loss:** estimated from an efficiency setting, 90% by default.
- **Total:** all of the above. The monitor and other devices are not included.
- **Calibration:** the user may enter one wall meter reading. The difference goes into the motherboard and
  fans estimate, which cannot go below zero.
- **Per app:** CPU watts above idle are split by CPU time, and GPU watts above idle by GPU time. The rest is
  listed as "Idle and system". Always labelled as an estimate.
- **Cost:** kWh times the user's price, per day, month and app. No price set means only kWh is shown.

The graph stacks CPU, GPU, estimated parts and power supply loss, with the usual history controls.

## 6. History

SQLite in WAL mode. The writer commits every 10 seconds, so a crash loses at most about 10 seconds.

| Level | Kept |
|---|---|
| 1 second | 3 days |
| 1 minute | 30 days |
| 5 minutes | forever |

- Each step stores average and peak. Network bytes and energy are stored as sums.
- Each time step is one row holding the system values plus a packed list of apps. Every app is kept. In the
  1 second level an app appears only when it is active or its memory changed by more than 1%, with a full
  list every minute.
- A level is deleted only after its rollup into the next level is committed.
- Expected size: about 190 MB for the first two levels (90 MB of seconds, 100 MB of minutes), plus about
  240 MB per year on a PC that is always on. Recording writes about 11 MB per hour to the disk. These are
  measured on synthetic data (130 apps, 24 active each second), not on real use: rows a tenth larger take
  about 310 MB per year, because one fewer fits on a page. The phase 1 soak replaces them with a
  measurement of real use. Settings shows the size.
- Range picks the level: up to 3 hours uses seconds, up to 30 days uses minutes, longer uses 5 minutes. If
  the preferred level no longer covers the range, the next one is used.
- The time menu has 5 minutes, 3 hours, 1 day, 3 days, 30 days, 1 year, all time and custom.
- Clock changes: samples are stored in UTC. If the clock moves back, new samples overwrite the overlap.
- If the database is damaged, it is renamed and kept, a new one is started, and the user is told.
- If the disk is nearly full (under 1 GB), recording stops and the user is told.

## 7. Screens

Layout, sizes and behavior follow `ui-notes.md`. The name, logo, icons and default accent are our own.

**Monitor.** Tabs: CPU, Memory, Disk, GPU, Net, Processes, Temp, Power. Memory-style used/total bar on GPU
for VRAM. Event badges above the graph. Hover popup, click for a past moment, drag to zoom, range slider.
App list with search, sort (current measure, publisher, app type, CPU priority) and Ctrl to pause.
Disk and GPU tabs total all devices, with a selector when there are several.

**Apps.** Publisher cards with unsigned apps first, search, and filters for activity, disabled, network
blocked and CPU priority.

**System.** Four sections: startup apps (on/off), services (start/stop), disk health (temperature, wear,
free space history), and file locks (choose a file, see what holds it).

**Events.** Search, filters, unread marks, grouped by day.

**Side panel.** App details, event details and settings. "About" shows the file's own description.

**Settings.** Run at startup, replace Task Manager, theme, accent, visible tabs, shortcuts, °C/°F, critical
temperatures, electricity price, power supply efficiency, wall reading, history size and clear, pause.

**Look.** Roboto, embedded. Icons are Solar Linear by 480 Design (CC BY 4.0), taken
from icons-d2 commit `8ba284d`. Only the icons in use are copied into `assets/icons`, and About credits the
author and license. They are simple vector paths, drawn directly and tinted by the theme. The app logo is our own. Light, dark and system
themes. Default accent teal `#0B7A7C` with white text; the choices also include purple, blue, green, orange
and pink. Each theme keeps its own accent.

**Hardware details.** A line under each graph shows what Windows Task Manager shows: CPU speed, processes,
threads, handles and uptime, with a per-core view; memory in use, cached, committed and hardware reserved;
disk read, write, active time and response time; GPU engines, VRAM and driver version.

**Accessibility.** Every action works from the keyboard with a visible focus mark. Controls expose a name,
role and action to screen readers. State is never shown by color alone.

**Drawing.** Direct2D and DirectWrite with software rendering. The window redraws only on input or new data.
If the graphics driver resets or the display changes, drawing resources are rebuilt.

## 8. App controls

| Action | How | Notes |
|---|---|---|
| Kill | End every process of the app, or one | Confirmation with "Don't ask again" |
| Suspend, resume | `NtSuspendProcess`, `NtResumeProcess` | Shows a paused state |
| Disable | Windows "Image File Execution Options" rule filtered by full path, then kill | Blocks before start, stays after restart |
| Block network | Windows Firewall rules, in and out, by path, in a "Task Control" group | Warn if Windows Firewall is off |
| CPU priority | Saved, set at start, checked every second | Low to High. No Realtime |

- **Moved apps:** some apps change folder with each update. If a new path has the same file name and the same
  valid publisher as a disabled or blocked app, the rule is extended to it.
- **Store apps:** if the rule does not stop one from starting, it is killed on launch. Phase 2 tests this.
- **Child processes:** blocking an app's network does not cover other programs it starts.
- **Protected:** core Windows processes, sign-in and security components, and Task Control itself cannot be
  killed, disabled, suspended or blocked. The buttons are gray and say why.
- **Failure:** every action reports the real result. A failed action never shows as done.

## 9. Events

| Event | Trigger |
|---|---|
| New app, unsigned app | First start of a path |
| App updated | File changed and its hash differs |
| Camera, microphone, location | Consent store change |
| Startup item added or changed | Run keys, startup folders, logon tasks |
| Service or driver installed or removed | Service manager changes |
| Hosts file changed | File watch, with added and removed lines |
| Browser extension added, or asks for more permissions | Profiles of Chrome, Edge, Brave, Opera, Vivaldi, Helium and Firefox |
| Critical temperature, and back to normal | Within 3 °C of the limit for 60 seconds |
| Slowdown | CPU or memory at 90% or more, or disk at 95% or more, for 30 seconds. Names the top app and duration |
| App crash or hang | Windows Application log |
| Start, shutdown, sleep, wake, unexpected shutdown | Windows System log |
| Disk health warning | Drive reports a problem, or its error counts rise |

GPU load is not a slowdown trigger, because games are expected to fill it. Critical temperature and disk
health also show a normal Windows notification. Events are kept until cleared.

On first run, existing apps, startup items, services and extensions are recorded silently as a baseline.

## 10. Task Manager replacement

- The switch adds a `Debugger` value for `taskmgr.exe` under Image File Execution Options, pointing to Task
  Control. This is a redirect that Windows supports, not an official "default task manager" setting.
- It is offered, ticked, at the end of installation and can be changed in Settings.
- When triggered, Task Control shows its running window. If none answers, it starts the scheduled task. If
  that fails too, it opens the original Task Manager.
- The cog menu has "Open Windows Task Manager".
- At each start it checks that the redirect still exists, since Windows updates may remove it. If it was
  removed, it tells the user and does not silently put it back.
- `restore-task-manager.reg` is installed beside the program, in case it is ever broken.

## 11. Install and uninstall

`taskcontrol.exe --install` copies itself, creates the data folder and scheduled task, and registers an entry
in Installed apps. `--uninstall` removes the redirect first, then disable rules, firewall rules, the task, the
CPU temperature driver (under the conditions in section 4) and the program. It asks whether to keep the
history. Both work without an installer framework.

## 12. Pause

Pause stops sampling, ETW and event detection until the window is opened again. Disable and network rules
keep working because Windows enforces them. The user chooses whether priority rules and the handling of
moved and Store apps also stay active, which needs light process monitoring.

## 13. Stability

- **Isolation:** sensors run on their own thread, so a slow driver cannot stall recording. A source that fails
  three times in a row is switched off, retried every minute, and shown as unavailable.
- **Crash recovery:** the scheduled task restarts the program after a crash, up to three times. A crash file is
  saved locally and never sent. An ETW session left behind by a crash is closed at the next start.
- **Correct identity:** a process is identified by its ID and start time, since Windows reuses IDs. Every action
  rechecks both just before it acts, so it cannot hit the wrong process.
- **System changes handled:** sleep and wake, clock changes, screen and scaling changes, remote desktop, driver
  resets, Windows Explorer restarts (the tray icon is added again), drives removed, disk full.
- **Undocumented Windows calls:** `NtQuerySystemInformation` and `D3DKMTQueryStatistics` are not guaranteed by
  Microsoft, although other task managers rely on them. Results are checked for sane values, and a call that
  stops working hides its data instead of crashing.
- **Database upgrades:** the schema has a version, and the file is backed up before it is changed.
- **Undo everything:** `taskcontrol.exe --restore` removes the Task Manager redirect and every rule the app has
  made, even if the window cannot open.
- **Release gate:** no phase is finished until all tests pass and a soak test shows no growth in memory or
  handles. Phases 1 to 4 run it for one hour, phase 5 for 24 hours.

## 14. Testing

- **Unit tests:** rollup averages, peaks and sums; range to level choice; graph downsampling keeping peaks;
  packed row round trip; slowdown and temperature detectors; power split adding up to the total; moved app
  matching; protected list.
- **Control tests:** a small test program that is killed, suspended, disabled, network blocked and given a
  priority. No test touches a real app.
- **Comparison:** CPU, memory, disk, GPU and network against Windows Task Manager; temperature and watts
  against HWiNFO and `nvidia-smi`.
- **Budget check:** a one-minute script that measures memory and CPU, with the window open and closed.
- **UI:** screenshots of each screen in both themes, at 100% and 150% scaling.

## 15. Phases

Each phase leaves a usable program. Until phase 5 adds installation, it is started by hand with an admin
prompt and stops at logoff.

1. **Recorder and Monitor:** sampling, database, CPU, Memory, Disk, GPU, VRAM, Net and Processes tabs, themes, tray, Win+Ctrl+A.
2. **Apps:** Apps screen, details panel, kill, suspend, disable, block network, priority.
3. **Events:** all events except temperature and disk health, badges, slowdowns, crash log.
4. **Temp and Power:** sensors, built-in driver setup, both tabs, cost, temperature event.
5. **System and setup:** System screen, disk health event, remaining settings, custom shortcuts, pause, Task Manager replacement, install, and uninstall including the driver.
6. **Advanced:** the eight features in section 18.

The 24 hour soak test runs after phase 5 and again after phase 6.

## 16. Tested so far

A throwaway program was run on this PC on 2026-12-26, without admin rights.

| Question | Result |
|---|---|
| Window memory, software drawing | 14.9 MB private, 17.4 MB committed. Median frame 1.2 ms |
| Window memory, GPU drawing | 12.8 MB private, 59.3 MB committed. Median frame 0.6 ms |
| Snapshot of all 358 processes | 3.5 ms |
| GPU use of the 197 processes readable without admin | about 4.3 ms |
| CPU watts from Windows' own counter | Works, without admin |

The test window was simpler than the real one, so the 40 MB budget stays. Software drawing is chosen: private
memory is similar, but it commits less than a third as much and does not depend on the graphics driver.

## 17. To prove early

Each is tested at the start of its phase, before other work depends on it.

| Phase | Question | If it fails |
|---|---|---|
| 2 | Does the disable rule stop Store apps? | Kill on launch |
| 2 | Does a firewall rule cut connections that are already open? | Say so, and offer to restart the app |
| 4 | Does PawnIO's module read this CPU's temperature? | Temp tab shows GPU and disks only |
| 4 | Can the carried PawnIO files be set up without PawnIO's own installer window? | Run its installer silently from inside Task Control |
| 5 | Can the original Task Manager be opened while the redirect is on? | Remove the redirect briefly, open it, then restore it |
| 5 | Does the redirect cover every way of opening Task Manager? | List the ones it does not cover |

## 18. Advanced features

| | Feature | How | Cost when unused |
|---|---|---|---|
| 1 | Freeze finder: what a "Not responding" app is waiting for | Windows Wait Chain Traversal | None |
| 2 | Memory leak finder | Our own history | Almost none |
| 3 | Automatic rules | Existing samples | Almost none |
| 4 | Efficiency mode per app, remembered | `SetProcessInformation` | None |
| 5 | Connections per app: remote address, port, state | `GetExtendedTcpTable`, `GetExtendedUdpTable` | None |
| 6 | Compare periods, and lifetime totals per app | Our own history | None |
| 7 | Game FPS and frame time history | Windows graphics ETW events | Runs only while a game is in front |
| 8 | Stutter finder: a 30 second trace that names the driver causing delays | Kernel ETW interrupt events | None, started by hand |

- **Freeze finder** is a button in the details panel. It names the blocking app or says that Windows gives no
  answer. It never kills anything by itself.
- **Memory leak finder** adds an event when an app's memory has grown for 6 hours, by at least 500 MB and
  without falling back by more than 10%. It says "may be leaking", because growth can be normal.
- **Automatic rules** have one app, one limit (CPU, memory, disk or network), a duration and one action: notify,
  lower priority, or Efficiency mode. They never kill or disable. Protected apps cannot have one. Each time a
  rule acts it writes an event, and its change is undone when the app is back under the limit for the same time.
- **Efficiency mode** is not available for protected apps.
- **Connections** are shown live and not stored. Addresses are not looked up online, so no names are fetched.
- **Compare** is a switch on the Monitor graph that draws the previous period behind the current one, and a
  totals card in the details panel (CPU time, network, energy, cost, time running).
- **Game FPS** stores the game, average FPS and slowest 1% frame time each second, using new fields. A "game" is
  a full-screen app using the GPU, or one the user marks. A graphics API that gives no data shows no FPS.
- **Stutter finder** needs exclusive use of a Windows trace. If another tool holds it, the app says which
  session and stops.

**Stored data stays compatible.** Packed rows carry a format version and a field mask, so later phases can add
fields without rewriting old history.
