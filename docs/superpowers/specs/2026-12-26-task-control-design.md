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
| Installed size | under 7 MB, including the carried driver files (about 150 KB, section 4) | 78 MB |

Each build phase ends by measuring these. A missed budget is reported and fixed before the next phase.

## 2. Scope

**In:** live and historical CPU, memory, disk, GPU, VRAM, network, process count, temperature and power;
electricity cost; app list and details; kill, disable, block network, CPU priority, suspend; events;
slowdown finder; crash and restart log; startup apps; services; disk health; file lock finder; themes and
accent colors; custom shortcuts; pause; Task Manager replacement; the eight
advanced features in section 18.

**Out:** remote PCs, AI/MCP, online insights and threat checks, licensing, updates that install without being asked, other languages,
mascot, external widgets, drag-and-drop customization, custom alert popups, Do Not Disturb, first network
connection event, disabling or blocking a whole publisher, tray gauges, graph pins, idle shading,
Admin Lock, battery monitoring.

**Added on 2026-12-28, in work (not yet in the program):**

- **Run new task:** start a program or command with arguments, optionally as administrator.
- **Restart Explorer:** restart the taskbar and the desktop when they hang. Open folder windows close, so it asks first.
- **Single processes with their IDs:** an app's processes, each with its ID, share and memory, and actions on one of them.
- **Process tree:** the parent and child processes of an app, in order, with their command lines where Windows allows.
- **CPU cores for an app:** limit an app to chosen logical processors, optionally kept each time it starts.
- **Memory dump:** save a process's memory to a file. The file may hold passwords, so the program warns first.

The app makes no network requests unless the user lets it look for updates; the setup asks (section 19).

## 3. Structure

One executable, one long-running process and no service. It needs nothing else installed: no runtime, no
separate download, no second installer. We write no driver, but the program carries one third-party driver
(see section 4).

- A scheduled task starts it at logon with highest privileges, so there is no admin prompt each time.
- It records from the tray. The window and its graphics resources are created on open and freed on close.
- Starting it again only signals the running copy to show its window. The signal is a named event that
  normal-privilege programs may set but that carries no data, so it cannot be used to issue commands.
- Nothing is recorded before logon or after logoff.

**Threads:** UI, sampler (once per second), ETW consumer, database writer, sensors, event watcher, app
control, disk health.

**Dependencies:** `windows` and `rusqlite` with bundled SQLite. Anything more needs a reason in the plan.

| Module | Job |
|---|---|
| `sample` | One system and per-process snapshot per second |
| `etw` | Process starts and stops, network bytes per process |
| `sensors` | Temperatures, watts, disk health |
| `apps` | Turns processes into apps: name, icon, publisher |
| `facts` | Signature, hash, version details |
| `db` | Storage, rollup, range queries |
| `control` | Protected list, kill, suspend, priority |
| `block` | Disable, block network |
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
driver. So Task Control carries the official, unmodified, signed PawnIO files: the driver is three files of
about 150 KB together, and the AMD module is a few KB.

- **Setup:** Task Control sets the driver up itself, without PawnIO's own installer, the first time CPU
  temperature is turned on, after one question that says a driver will be installed. Only if that cannot be
  done without a window is PawnIO's installer (3.4 MB) carried instead and run silently; it then does not
  count in the program size.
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
- **Total:** all of the above. The monitor and other devices are not included. Without NVML, GPU watts are
  unknown: the Power tab shows the percent of the power limit, and the total says "without GPU".
- **Calibration:** the user may enter one wall meter reading. The difference goes into the motherboard and
  fans estimate, which cannot go below zero.
- **Per app:** CPU watts above idle are split by CPU time, and GPU watts above idle by GPU time. Idle watts
  are the lowest minute average of this week and last week. The rest (idle, estimated parts, power supply
  loss) is listed as "Idle and system". Always labelled as an estimate.
- **Cost:** kWh times the user's price, per day, month and app. Cost per app covers at most 31 days. Today's
  price is used for all history. No price set means only kWh is shown.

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
- Phase 4 (temperatures and energy) adds about 30 MB once and 8 MB per year, measured on made-up rows.
- Phases 2 to 5 use schema version 2. Before the upgrade, a full copy of the history file is made. It is
  deleted after 30 days. If the copy fails, the file is not changed and only the live view works.
- Range picks the level: up to 3 hours uses seconds, up to 30 days uses minutes, longer uses 5 minutes. If
  the preferred level no longer covers the range, the next one is used.
- The time menu has 5 minutes, 3 hours, 1 day, 3 days, 30 days, 1 year, all time and custom.
- Clock changes: samples are stored in UTC. If the clock moves back, new samples overwrite the overlap.
- If the database is damaged, it is renamed and kept, a new one is started, and the user is told.
- If the disk is nearly full (under 1 GB), recording stops and the user is told.

## 7. Screens

Sizes, fonts and colors follow `ui-notes.md`. The arrangement below is the one approved on 2026-12-28. The
name, logo, icons and default accent are our own.

**Window.** A rail at the left, 68 wide, holds Monitor, Apps, System and Events, with Run (once it exists) and
Settings at the bottom. The chosen item has a rounded fill, and unread events show as a count on Events. There
is no bottom bar and no cog: About and Exit are in Settings.

**Glass.** Each piece of glass is one rounded shape built from layers: the blurred view behind it, stronger
color saturation, a tint from top to bottom, a thin light rim and a soft shadow. It is used for the window
ground and the rail, the side panel, menus, dialogs and tooltips, but not for the graph or the lists, and never
on top of other glass. The look follows the MIT-licensed parts of the Smooth shell, and screens leave the page
without a solid fill so that the glass shows what is behind it. Without transparency in Windows, or in high
contrast, every surface is solid.

**Motion.** Panels, menus, dialogs, hover and scrolling move on short springs that can be interrupted at any
point. Graphs and numbers do not move, nothing is drawn at rest, and nothing moves when Windows' animations are off.

**Monitor.** Tabs in one row: CPU, Memory, Disk, GPU, Net, Processes, Temp, Power. Each page has one headline,
the value of the chosen tab with one plain sentence beside it, then the graph, a line of facts and the range
buttons. Memory-style used/total bar on GPU for VRAM. Event marks are small dots on the graph's bottom line.
Hover popup, click for a past moment, drag to zoom, and a range slider when the graph is not live. App list
with search, sort (current measure, publisher, app type, CPU priority) and Ctrl to pause. A row opens in place
with its actions and processes; Details opens the side panel. Disk and GPU tabs total all devices, with a
selector when there are several.

**Apps.** Publisher cards with unsigned apps first, search, and filters for activity, disabled, network
blocked and CPU priority.

**System.** Four sections: startup apps (on/off), services (start/stop), disk health (temperature, wear,
free space history), and file locks (choose a file, see what holds it).

**Events.** Search, filters, unread marks, grouped by day.

**Side panel.** App details, event details and settings. "About" shows the file's own description.

**Settings.** Run at startup, replace Task Manager, theme, accent, visible tabs, shortcuts (show the window,
pause), CPU temperature on/off, °C/°F, critical temperatures, electricity price, power supply efficiency,
wall reading, history size and clear, pause, "Open Windows Task Manager". Clearing the history keeps events
and disk health.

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
| Suspend, resume | Process state change object (`NtCreateProcessStateChange`) | Shows a paused state |
| Disable | Windows "Image File Execution Options" rule filtered by full path, then kill | Blocks before start, stays after restart |
| Block network | Windows Firewall rules, in and out, by path, in a "Task Control" group | Warn if Windows Firewall is off |
| CPU priority | Saved, set at start, checked every second | Low to High. No Realtime |

- **Suspended apps** run again when Task Control ends, also after a crash. This is still to be proven; if it
  does not hold, `NtSuspendProcess` is used.
- **Disable rule:** a subkey of our own under the file name's key, with the full path as filter and Windows'
  `systray.exe` as `Debugger`, so a start runs that instead and it ends at once. Other programs' entries are
  not changed, and if one is in the way the app is not disabled and the reason is shown.
- **Rule keys** get fixed rights, so that normal programs cannot change them.
- **Removed rules:** a disable or network rule that another program removed is shown and not put back.
- **Parts of Windows** outside the protected list (files under the Windows folder) can be disabled or blocked,
  but it always asks first.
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

A repeat of the same thing shortly after the last one does not make a new event: the stored one gets a later
end and a count, and is unread again. One event takes repeats for at most 24 hours. New or updated files of
Windows are one event per day.

GPU and disks have critical temperatures from the start. The CPU has none until the user sets one, because
modern Ryzen processors reach about 95 °C by design under full load.

On first run, existing apps, startup items, services and extensions are recorded silently as a baseline.

## 10. Task Manager replacement

- The switch adds a `Debugger` value for `taskmgr.exe` under Image File Execution Options, pointing to Task
  Control. This is a redirect that Windows supports, not an official "default task manager" setting.
- It is offered, ticked, in the window that opens after installation and can be changed in Settings.
- The redirect exists only while Task Control runs, or after a crash. It is set at each start and removed at
  each orderly end (exit, logoff, shutdown, update, uninstall), and Windows drops it at a restart. After Exit,
  Ctrl+Shift+Esc opens the original Task Manager.
- When triggered, Task Control shows its running window. If none answers, it starts the scheduled task. If
  that fails too, it opens the original Task Manager.
- Settings and the tray menu have "Open Windows Task Manager".
- If something else removes the redirect while Task Control runs, the switch goes off, the user is told, and
  it is not put back.
- `restore-task-manager.reg` is installed beside the program, in case it is ever broken.

## 11. Install and uninstall

`taskcontrol.exe --install` copies itself, creates the data folder and scheduled task, and registers an entry
in Installed apps. `--uninstall` removes the redirect first, closes running copies, then removes disable
rules, firewall rules, the CPU temperature driver (under the conditions in section 4), the task and the
program. It asks whether to keep the history. Both work without an installer framework.

## 12. Pause

Pause stops sampling, ETW and event detection until the window is opened again, or the program or the PC
restarts. Disable and network rules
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

Each phase leaves a usable program. Until installation is added, it is started by hand with an admin prompt
and stops at logoff. Installation and start at logon, part of phase 5, are built first.

Phases 2 to 5 share one base and are built side by side. Plans:
[phase 2](../plans/2026-12-26-phase-2-apps.md),
[phases 3 and 4](../plans/2026-12-26-phase-3-4-events-and-power.md),
[phase 5](../plans/2026-12-26-phase-5-system-and-setup.md).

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

Each is tested before other work depends on it. All questions are in the "To prove" sections of the plans:
[phase 2](../plans/2026-12-26-phase-2-apps.md) section 5,
[phases 3 and 4](../plans/2026-12-26-phase-3-4-events-and-power.md) section 7,
[phase 5](../plans/2026-12-26-phase-5-system-and-setup.md) section 6. These can only be answered on the
owner's PC:

| Plan | Question | If it fails |
|---|---|---|
| R2 | Does the disable rule stop Store apps? | End them at launch, and say so |
| R3 | Does a new firewall rule cut connections that are already open? | Say so, and offer to restart the app |
| Q2 | Are sleep and wake logged with the expected event IDs? | Read other event IDs |
| Q3 | Does PawnIO's module read this CPU's temperature? | Temp tab shows GPU and disks only |
| Q4 | Do other monitoring programs share the lock used to read it? | Drop sudden jumps |
| Q8 | Does the energy meter device give a running CPU total? | Use the Windows performance counter |
| Q9 | Does the NVIDIA driver report GPU temperature and power limit share to Windows? | Temperature from NVML |
| Q10 | Does NVML give GPU energy with little memory use? | Power times time, or power limit times share |
| Q11 | Do the SATA drives report temperature without being woken? | Only NVMe, others while awake |
| Q12 | Are the power estimates near a wall meter? | Correct the constants |
| P6 | Is the redirect gone after a restart? | Permanent key, removed at exit, and a cleanup task at logon |
| P7 | Which ways of opening Task Manager does the redirect cover? | List the others in Settings |
| P9 | Do the SATA drives report wear? | "Not reported" |
| P11 | Does Defender accept the redirect and the unsigned program? | Tell the user what was blocked |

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

## 19. Updates

Until the first release is published, GitHub answers 404, and the program says "No new version is published."

**What is asked.** Updates are off until the user turns them on, and only the installed copy takes them. The
first setup recommends them together with the installation; nothing is asked before its last step, and
skipping it leaves them off. It looks once a day; only "no connection" is tried again after an hour. "Check
now", in Settings and in About, looks once, also while updates are off, and leaves them off. While a new
version is offered, Settings has a dot in the rail, and a strip above every page has "Update now" and "Later"
(on Monitor the strip about an overload goes first). A new version is stored and named in one tray message; a
click on that opens the window. Nothing is downloaded before the user asks for it. A release is two fixed files in the releases of
a public GitHub repository that holds only the finished program: `update.txt` and `taskcontrol.exe`. GitHub
sees the internet address of the PC, and nothing else: no version and no ID.

**How it is asked.** A short-lived child process without administrator rights does the network part with
WinHTTP, and what it returns is treated as untrusted. HTTPS on port 443 only, TLS 1.2 or 1.3, the user's proxy
(one that needs a password is not supported), no cookies, no sign-in. It follows at most 5 redirects, only to
`github.com` and names ending in `.githubusercontent.com`.

**What is believed.** `update.txt` is at most 8 KB. Its first line is the signature of all the rest (ECDSA
P-256 with SHA-256, as 128 hex digits); then `Task Control update 1`, `version`, `size`, `sha256`,
`min_schema` and one `new` line for each thing that is new. It names no address. A version is offered only if
it is newer than the program and not older than the highest signed version that was seen. If the history of
this PC is older than `min_schema`, the version has to be installed by hand.

**Installing.** One click on "Update now", in the strip, in About or in Settings, does all of it: download,
check, installation and restart. The progress, "Cancel", a failure and "Try again" are in the same place. The
new version opens its window if that was open, and says once in the strip that it is there. A version that has
to be installed by hand has "Copy address" instead.

The program is downloaded into its own folder, which only administrators change, as
`taskcontrol.update.exe` (at most 32 MB). Its size and hash are checked through a handle that stays open, so
that what was checked is what starts. It then installs itself with `--install --quiet`. An update is refused
while an app is suspended or being uninstalled, a memory dump is saved or the data is moved.

**The way back** exists only during the installation. The new copy has to report that it runs and whether the
history is open, within 5 minutes. If it ends, does not answer, or cannot take over a history that had to be
changed, it is closed, the history from before (`history.v<N>.bak`) is put back and the old program is
restored and started. The newer history file is kept under another name; what was recorded in between is only
there. After a successful update there is no automatic way back. After a power cut late in the installation the
new version stays.

**Keys.** The program carries two public keys, a main and a spare one; either is enough. The private keys are
password-protected files outside the repository, the spare one kept elsewhere. A lost or leaked main key is
replaced by a release signed with the spare. With both lost, everyone installs by hand. Whoever has a signing
key and the GitHub account can run code as administrator on every PC that installs the update.

**Releases.** `tools/release.ps1 -NewKey` makes a key. Otherwise it builds, signs and checks a release from a
clean `main` with the program's own code, into `.claude/cache/release/<version>`. It uploads nothing. A bad
release is replaced by a higher version, never withdrawn. Someone who only withholds updates is not noticed.
