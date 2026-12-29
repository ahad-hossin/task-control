<p align="center">
  <img src="docs/images/film.webp" width="100%"
       alt="A short film of Task Control: it names the app that slows the PC down, goes back in time, ends the app, explains the stutters of a game, shows watts and cost, switches off a new startup item, and finds what an uninstalled app left behind">
</p>

<h1 align="center">Task Control</h1>

<p align="center">
  A light task manager for Windows 11 that remembers what your PC did, and which app did it.
</p>

<p align="center">
  <a href="https://github.com/ahad-hossin/task-control/releases/latest"><b>Download</b></a>
  &nbsp;&middot;&nbsp;
  <a href="https://ahad-hossin.github.io/task-control/">Try it in your browser</a>
  &nbsp;&middot;&nbsp;
  <a href="https://github.com/ahad-hossin/task-control/releases">What is new</a>
  &nbsp;&middot;&nbsp;
  <a href="#what-it-does">What it does</a>
  &nbsp;&middot;&nbsp;
  <a href="#known-limits">Known limits</a>
</p>

<p align="center">
  <a href="https://ahadhossin404.gumroad.com/coffee"><img src="docs/images/support.svg" height="44" alt="Support Task Control: buy me a coffee"></a>
</p>

![The Monitor page: the CPU graph jumps to 89%, and a sentence names Update Helper as the cause](docs/images/monitor-dark.webp)

Your PC was slow ten minutes ago, and now everything looks fine. Task Control records what every app uses, so you
can click that moment on the graph and see which one it was.

It is one program file that sits in the tray, with no account and no telemetry. It is not a virus scanner and not
a tuning tool: it shows and explains, and it changes something only when you say so or have set a rule for it.

> **The state of it.** It is young. So far it has been developed and used on one PC.
> Read the [known limits](#known-limits) before you rely on it.

## What it does

### See what happens, and what happened

- **Monitor.** Tabs for CPU, Memory, Disk, GPU, Net, Processes, Temp and Power. Each has one large value, a plain
  sentence about who uses the most, a graph, and the list of apps. Tabs you do not need can be hidden.
- **Any past moment.** Click the graph, and the list shows what each app used at that time. Drag to zoom in.
  Choose 5 minutes, 1 hour, 3 hours, 1 day, 3 days, 1 month, 1 year, all time, or a range of your own.
- **Compare with the time before.** Draws the period before as a second line, and says how much more or less it is.
- **A list that holds still.** Hold Ctrl and no row moves while you aim. Search by name, publisher or process ID,
  and hide the programs of Windows if you want to see only your own.
- **More about each part.** Per core shows every logical processor. With several disks or graphics cards you can
  choose one and see only the apps that use it. Net tells sent from received. Memory shows what is promised to
  apps, what is cached, and the page file.
- **Events on the graph.** Small dots mark what happened at that time, such as a crash or a new app.

### Processes

![The process table with CPU, memory, disk, network, GPU and power of each app](docs/images/processes.webp)

- **The process table.** Apps, background processes and Windows processes in three groups. What an app has started
  stands below it as a tree, and can be counted as part of it. The status says when something does not respond, is
  suspended, or runs in efficiency mode.
- **23 columns.** Among them disk read and write, download and upload, graphics memory, power, threads, handles,
  priority, user, administrator rights, publisher, path and command line. Choose, sort and resize them.
- **End, suspend, resume.** For a whole app, for one process, or for a process with everything it started.
  You can also end an app and open it again.
- **CPU priority, efficiency mode and CPU cores.** Task Control can keep your choice each time the app starts.
- **Disable.** The app is ended and cannot start until you enable it again, also after a restart.
- **Block network.** Windows Firewall rules, in and out, for this one app.
- **Automatic rules.** One sentence per app: when its CPU, memory, disk or network use is over a limit for some
  time, tell me, lower its priority, or use efficiency mode. The change is undone when the app is back under the
  limit. A rule never ends or disables anything.
- **What is it waiting for?** For an app that does not respond, Task Control asks Windows what it waits for:
  another program, the network, a file on another computer. Windows cannot always tell.
- **Save memory dump.** Writes the memory of a process to a file, for developers. It can hold passwords, so the
  program warns you first and only administrators can open the file.

### Know an app

![The details of a game: buttons to end, disable or block it, what it uses now, its frame rate and its stutters](docs/images/details.webp)

- **Who made it.** Publisher, whether the signature is valid, version, country, dates, when it was first seen,
  where its file is, and its SHA-256 hash.
- **What it has used.** Time running, CPU time, data sent and received, energy and its cost since the history began.
  Also when it last used the network, microphone, camera or location.
- **Connections.** The addresses it is connected to now, with the port and whether they are in your network or on
  the internet. They are only shown: no names are looked up, and nothing is stored.
- **All apps in one place.** The Apps page lists what has run lately by publisher, unsigned apps first. Filters show
  only apps that are disabled, have no network, or have a priority or a rule.

### Events and alerts

![The Events page, by day: a startup item added, an app updated, the microphone used, an app crashed](docs/images/events.webp)

- **Events, the diary.** New and updated apps. Use of the camera, microphone and location. New startup items,
  services and drivers. Changes to the hosts file. New browser extensions and new permissions they ask for, in
  Chrome, Edge, Brave, Opera, Vivaldi, Helium and Firefox. Slowdowns, crashes, apps that hung. Starts, shutdowns,
  sleep and sudden restarts. Temperature and disk health. Each event says what it means.
- **Slowdowns with a name.** When the CPU or memory is at 90% or the disk at 95% for 30 seconds, the event names
  the app that used the most.
- **Alerts, the short list.** Only what may need a decision: an app that crashed or hangs, one that uses far more
  than it usually does, memory that keeps growing, a PC almost out of memory, a part that is too hot, a disk that
  is failing or filling up, a sudden restart, a game that stuttered, a web address that was led elsewhere, a new
  program without a signature that starts with Windows or runs from an odd place.
- **It learns what is usual.** An app is compared with its own last 14 days. In doubt, nothing is said.
- **You decide.** Each alert explains itself, shows its numbers and offers what helps, such as End, Lower
  priority, Block network, Wait, or "It is normal". Windows notifications for alerts come at most once in 10 minutes
  and never over a full-screen game or film, and you can switch them off. Heat and disk health have their own.

![An alert says that a game stuttered while Cloud Drive used the disk, and offers what to do](docs/images/alerts.webp)

### Temperature, power and cost

![Energy and cost: today, yesterday, this month, per day and per app](docs/images/power.webp)

- **Temperature.** Disks, graphics card and, if you want, the CPU, in Celsius or Fahrenheit. Set a limit for each,
  and you get a message when it gets too hot.
- **Power.** Watts of the CPU and of NVIDIA graphics cards are measured. Memory, disks, motherboard, fans and the
  loss of the power supply are estimated, and marked with "~". A reading from a wall meter makes this better.
- **Cost.** Enter the price of one kWh and see the cost of today, this month and the last 31 days, and of each app.
  The share of each app is an estimate.

### Games

- **FPS.** The frame rate now, the average and the slowest 1% are shown on the GPU tab while you play, and kept in
  the history of the game. Windows reports the frames: the game is never opened, changed or injected into.
- **Game detection.** Known by Windows, by its files or by the shop it came from. You can mark a game yourself.
- **Stutters, and what happened at the same time.** Task Control counts the moments when the picture stood still.
  If the same thing was there again and again, it is named: an app that was busy, the game reading a lot from the
  disk, full graphics memory, too little memory, or heat. That is a hint, not a proof.
- **Does the PC stutter? Find the driver.** A check of 30 seconds that shows which driver held up the processor.

### System

- **Startup.** What starts when you sign in, with a switch for each: registry, startup folders, scheduled tasks and
  Store apps.
- **Services and drivers.** Start and stop services. Task Control says what each is needed for, and refuses those
  that Windows cannot run without. Drivers are only shown.
- **Disks.** Health as the drive reports it, life used, hours on, data written, errors, and the free space of each
  volume over 30 days, 1 year, or all time.
- **File locks.** Choose a file or folder that cannot be deleted, and see which programs have it open.
- **Virtual memory.** See how full the page file is, and set where it is and how large. The setting before is kept,
  so you can go back.
- **Run a program.** With arguments, and as administrator only if you ask for it. You see the full path before it
  starts. From here you can also restart Explorer when the taskbar or the desktop is stuck.

### Uninstall an app, and what it left behind

![The leftovers of a removed app, each with the reason why it is there, ticked and ready to remove](docs/images/uninstaller.webp)

- **Its own uninstaller first.** Then Task Control looks for files, settings and shortcuts that stayed.
- **You choose.** Finds are sorted into "Surely its own" and "Maybe not its own", and each says why it is there.
  What only looks similar is not ticked.
- **You can undo it.** Leftover files go to the Recycle Bin. Registry entries are saved first and can be put back.
  This does not cover what an uninstaller deletes itself, or what Windows deletes together with a Store app.
- **When the uninstaller is gone,** it can look for the files and settings of the app without one.

### At home on your PC

![The Look page of Settings: theme, accent color, language and the tabs on Monitor](docs/images/settings.webp)

- **In place of Task Manager,** if you want. Then Ctrl+Shift+Esc and the taskbar menu open Task Control.
- **In the tray.** One click opens or closes the window. Recording goes on without it, and can be paused.
- **When the PC is overloaded,** a line above everything names the cause, with a button to end it. New names and
  icons wait so that the program stays usable, unless you switch on "Keep full details". Recording goes on.
- **Your history.** Seconds are kept for 3 days, and the rest for 1 month. Choose another number of days or
  months, or keep all of it. Move it to another drive, or clear it.
- **One click to install.** Opening the file for the first time installs Task Control. Then come two short steps:
  how it looks, and a list of what else will be done. Everything on the list has a switch. Task Manager is not
  replaced and no driver is installed until you click Start.
- **Light and dark,** or like Windows, with six accent colors. Contrast themes of Windows are respected, and
  nothing moves when animations are off in Windows.
- **Keyboard and Narrator.** Everything can be reached with the keyboard, and has a name for a screen reader.
- **Search in Settings.** Everyday words work too, such as "dark" or "price".
- **English, German and Spanish.** Choose one in Settings, and the window changes at once.
- **Updates in one click.** "Update now" downloads, checks and installs the new version and opens it again. If the
  new version does not run, the old one is put back.
- **Your own AI, if you have one.** Claude or another program that knows MCP can read what runs here and flag what
  looks wrong. You allow each one yourself. Through Task Control it can look and flag, and never act: every flag
  waits for your decision. An AI that can use a terminal can still change your PC there.

![The Monitor page in the light theme](docs/images/monitor-light.webp)

## The keys

| Key | What it does |
|---|---|
| Win+Ctrl+A | Open or close the window, from any program. You can choose another shortcut |
| Ctrl+Shift+Esc | Open Task Control, if it stands in for Task Manager |
| Your choice | Pause recording. No key is set at first |
| Ctrl+F | Search on this page |
| Hold Ctrl | The list of apps holds still |
| Delete | End the selected app or process. With Shift, a process and everything it started |
| Right, Left | In the process table: open and close an app |
| Left, Right, Home, End | On the graph: move through time. With Ctrl, ten points at once |
| Enter | On the graph: hold the newest moment, or let it go |
| Esc | One step back: close, let go of the moment, or zoom out |
| F5 | Read again, on System and in the list of installed apps |
| Tab, arrows, Enter | Reach and use everything else |

## Safety, and the way back

A program with administrator rights has to be careful. So:

- **Protected processes.** Core parts of Windows, sign-in and Windows Defender cannot be ended, disabled,
  suspended or blocked here. The program says why.
- **It asks first** before it ends or disables an app, until you tell it not to.
- **Suspended apps run again** when Task Control ends, also after a crash.
- **Task Manager is never removed.** Exit Task Control, and the original opens again. Windows also forgets the
  setting at each restart, so a broken copy cannot lock you out. Settings has a button for the original too. If it
  ever does not open, the file `restore-task-manager.reg` in `C:\Program Files\Task Control` brings it back.
- **One command undoes the rules.** `taskcontrol.exe --restore` enables all disabled apps, allows all blocked
  networks and gives Task Manager back, even if the window cannot open.
- **Uninstalling cleans up.** It removes these rules, the scheduled task and the CPU temperature driver, if Task
  Control installed that. It asks whether to keep your history. Startup items you switched off stay off.

## Getting it

You need Windows 11, 64-bit.

1. Download `taskcontrol.exe` from the [latest release](https://github.com/ahad-hossin/task-control/releases/latest).
2. Start it. The file has no certificate, so Windows may warn about an unknown publisher. Continue only if you got
   it from the address above.
3. Windows asks for administrator rights. If you allow them, Task Control installs itself and opens. Without them
   it does not open.
4. The setup shows what it will do next: replace Task Manager, look for updates, read the CPU temperature with a
   driver, and delete history older than 1 month. Switch off what you do not want, and click Start.

To try it without installing, start it with a folder for its history: `taskcontrol.exe --data D:\Try`.

To remove it, open Installed apps in the Settings of Windows.

**Why administrator rights?** Without them Windows does not tell which app uses the network, does not let one
program look at all others, and allows no lasting rules, no control of services and no driver for the CPU
temperature. Once installed, Task Control starts at sign-in without asking again. Its folder and its history can be
changed by administrators only.

**Build it yourself.** With [Rust](https://rustup.rs/) and the C++ build tools of Visual Studio, run
`cargo build --release`. The program is then in `target\release`.

## What it costs

These are limits the project sets itself, not promises for every PC. `tools\budget.ps1` checks them.

| | Limit | Measured, on average |
|---|---|---|
| Memory in the tray | under 15 MB | 11 MB |
| Memory with the window open | under 40 MB | 23 MB |
| CPU, of the whole processor | under 0.5% | 0.05% in the tray, 0.1% with the window |
| Program file | under 7 MB | 6.9 MB |

The averages are from version 0.2.2 during 20 hours of real use, on a PC with 24 logical processors. Single readings
in the tray reached 19 MB. While the PC itself runs out of memory, Task Control holds on to about 13 MB more, on
purpose: it has to answer at once when you need to end something. On that PC this was the case a third of the time.

The history needs space too. These numbers were measured with made-up data of 130 apps, not with real use.

| | Measured |
|---|---|
| Seconds and minutes together | about 190 MB |
| 5-minute steps, on a PC that is always on | about 240 MB a year |
| Written to the disk while recording | about 11 MB an hour; 20 MB in the real use above |

Settings shows how large your history really is.

## Privacy

| What | Where it goes |
|---|---|
| History, events and settings | On your PC, in `C:\ProgramData\Task Control` or a folder you choose. Only administrators can open it |
| Memory dumps | Into the same folder, only when you save one |
| Notes about crashes of Task Control | Into the same folder. They are never sent |
| Addresses your apps connect to | On the screen, and nowhere else. Your own AI can see them too, if you let it look |
| The look for updates | To GitHub, once a day if you allow it, or when you click "Check now". GitHub sees your internet address, nothing else |
| The download of an update | From GitHub, only after your click. It is installed only if it is signed with one of the two keys of this project |
| A click on "Support Task Control" | Opens the page of the maker at Gumroad in your browser. Task Control itself sends nothing |
| What your own AI reads | To the company that runs that AI. Off until you switch it on. Your user name is taken out of paths, and command lines are left out unless you allow them |

Task Control makes no other connection to the internet.

## Known limits

- **No certificate.** Windows and some antivirus programs may warn about the program file. Replacing Task Manager
  can cause such a warning too, because harmful programs use the same setting.
- **One PC so far.** Other hardware may show less, or show it wrong. Please open an
  [issue](https://github.com/ahad-hossin/task-control/issues) if you see that.
- **Updates.** The first update from inside the program, from 0.2.0 to 0.2.1, worked. It was tried on one PC.
- **CPU temperature** needs a driver, because Windows does not tell programs. PawnIO by namazso, signed by
  Microsoft, comes with Task Control. The setup installs it when you click Start, unless you switch it off there.
  It works with AMD Ryzen, Threadripper and EPYC, and not yet with Intel.
- **Watts of graphics cards** are known for NVIDIA only. The watts of the CPU need an energy meter that Windows
  can read.
- **FPS.** Some games do not tell their frame rate. Generated frames are counted too.
- **Recording** begins when you sign in and ends when you sign out.
- **Blocked networks.** Connections that are open already may stay open until the app is started again. The block
  needs Windows Firewall to be on, and does not cover other programs that the app starts.
- **Startup.** Items set by policies and other hidden places are not listed.
- **Screen readers.** Everything has a name for Narrator, but nobody who relies on one has tried it yet. Other screen
  readers may not be allowed to read the window, as it runs as administrator.
- **German and Spanish** have not been checked by native speakers. Messages of Windows itself stay in the language
  of Windows, and some details in the history stay in English.

## The code

Task Control is written in Rust, as one program without a service. It has two direct dependencies: `windows`, for
the functions of Windows, and `rusqlite`, with SQLite inside. The window is drawn by the program itself.

| Folder or file | What is in it |
|---|---|
| `src/sample`, `src/sensors` | Reads the PC once a second: apps, disks, graphics, temperature, watts |
| `src/recorder.rs`, `src/db.rs` | Puts it together and keeps the history |
| `src/events`, `src/alerts` | Notices what happens, and what is unusual |
| `src/control.rs`, `src/block.rs` | End, suspend, priority, disable, block |
| `src/system`, `src/uninstall` | Startup, services, disks, file locks, and the uninstaller |
| `src/ai` | The connection for your own AI |
| `src/update`, `src/setup` | Updates, installation and removal |
| `src/ui` | The window |
| `tools/film.ps1` | Draws the film and the pictures above from the real screens, with made-up apps |
| `site` | The website. GitHub publishes it as it is on `main`. `tools/film.ps1 -Site` makes its clips |
| `web` | Builds the app for the website: `python web/build.py` after a change to the window |

`cargo test --lib` runs the tests. Tests that need administrator rights run on GitHub. The
[design document](docs/superpowers/specs/2026-12-26-task-control-design.md) explains the decisions. Changes come
as pull requests to `main`, with commit messages in the form of
[Conventional Commits](https://www.conventionalcommits.org/).

## Support

Task Control is free and has no ads. If it helped you, you can
[buy me a coffee](https://ahadhossin404.gumroad.com/coffee). Reports of what does not work on your PC help just as
much: please open an [issue](https://github.com/ahad-hossin/task-control/issues).

## License

Task Control is free software under the [GNU General Public License 3.0](LICENSE). These parts keep their own
licenses:

| Part | From | License |
|---|---|---|
| Icons | [Solar](https://www.figma.com/community/file/1166831539721848736) by 480 Design | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| Font | Roboto | [SIL Open Font License](assets/fonts/LICENSE.txt) |
| Motion and glass | Parts of [Smooth](https://github.com/fursonek/smooth) | [MIT](assets/motion/LICENSE.txt) |
| CPU temperature | [PawnIO](https://github.com/namazso/PawnIO) by namazso | [GPL 2 or later, and LGPL 2.1](assets/pawnio/README.txt) |

Task Control is not affiliated with Microsoft. Windows is a trademark of Microsoft.
