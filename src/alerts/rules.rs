//! What is unusual: decides once a minute, on numbers alone, so that whole weeks can be played
//! through in a test.
//!
//! **In doubt nothing is told.** A program that somebody works in, or started from what they work
//! in, may do as it likes. Everything else is compared with the most it has done itself in the last
//! 14 days, above a floor, for at least ten minutes. The numbers were chosen with the weeks in
//! `tests`.

use std::collections::{HashMap, HashSet};

use super::store::Found;
use super::{text, Cause, DAY};
use crate::ai::Level;
use crate::apps::{self, AppKind, AppMeta};
use crate::control::guard_of;
use crate::facts::Sign;
use crate::model::{Entry, A_CPU, A_DISK_W, A_MEM, A_NET_TX};

/// How far back "usual" goes.
pub(super) const DAYS: i64 = 14;
const MINUTE: i64 = 60;
/// An app has a "usual" once it was seen on two days, the first of them this long ago.
const KNOWN: i64 = 2 * DAY;
/// What somebody worked in within this time before it began is their doing.
const WORKED: i64 = 30 * MINUTE;
/// How many times its usual most is far above it.
const FAR: u64 = 3;
/// Minutes that are looked at together, and minutes a smaller load must last.
const SPAN: usize = 10;
const LONG: u32 = 30;
/// The same for a new, unsigned program at an odd place, which has no usual yet.
const NEW: u32 = 20;
/// Minutes below half until a load is over.
const LOW: u32 = 3;
/// Minutes between two updates of what goes on.
const STILL: i64 = 10 * MINUTE;

/// 15% of the PC. A program that is stuck uses one processor, which is far less on a large PC.
const CPU: u64 = 1500;
/// KB each second: 20 MB written, 1 MB sent.
const WRITE: u64 = 20 * 1024;
const SENT: u64 = 1024;

const GB: u64 = 1 << 20;
const MB: u64 = 1 << 10;
/// Below this nobody looks at how the memory of an app grows.
const GROWS_FROM: u64 = 256 * MB;
/// Minutes of one step of growth, and steps that must all go up.
const STEP: u32 = 10;
const STEPS: u32 = 6;
const STEPS_IN_USE: u32 = 12;
/// Minutes with nearly no memory left, or too hot.
const FULL_FOR: u32 = 5;
const HOT_FOR: u32 = 5;
/// Minutes a new, unsigned program must have run where programs do not belong.
const PLACE_FOR: u32 = 10;

/// One app in one minute, on average: 0.01% of the PC, KB, KB each second.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Use {
    pub app: u32,
    pub cpu: u64,
    pub gpu: u64,
    pub mem: u64,
    pub read: u64,
    pub write: u64,
    pub down: u64,
    pub up: u64,
}

/// A sensor, in 0.1 °C.
#[derive(Clone, Debug)]
pub(super) struct Temp {
    pub key: String,
    pub name: String,
    pub value: u64,
    pub limit: u64,
    /// Which of the values of an app heats it: `None` for a disk.
    pub of: Option<fn(&Use) -> u64>,
}

pub(super) struct Minute<'a> {
    pub t: i64,
    pub cores: u32,
    /// Used and all, in KB.
    pub mem: Option<(u64, u64)>,
    /// Whether what apps send is known.
    pub net: bool,
    pub temps: &'a [Temp],
    pub apps: &'a [Use],
}

/// What the rules may ask about an app that stands out.
pub(super) trait World {
    fn meta(&self, app: u32) -> Option<AppMeta>;
    /// When somebody last worked in it, or in a program that started it.
    fn worked(&self, app: u32) -> Option<i64>;
    /// It, or what started it, has a window now.
    fn window(&self, app: u32) -> bool;
    /// It was started from a command line or a development program somebody works in.
    fn typed(&self, app: u32, since: i64) -> bool;
    /// Since when new apps are noticed.
    fn from(&self) -> Option<i64>;
}

// ----- What an app is -----

/// Their purpose is to be busy in the background: they build, convert, copy, or hold a whole PC.
const BUSY: [&str; 52] = [
    "rustc",
    "cargo",
    "cl",
    "link",
    "lld",
    "lld-link",
    "rust-lld",
    "clang",
    "clang++",
    "clang-cl",
    "gcc",
    "g++",
    "cc1",
    "cc1plus",
    "ld",
    "ninja",
    "msbuild",
    "csc",
    "vbcscompiler",
    "javac",
    "ffmpeg",
    "handbrakecli",
    "x264",
    "x265",
    "7z",
    "7zg",
    "winrar",
    "robocopy",
    "vmmem",
    "vmmemwsl",
    "vmwp",
    "vmware-vmx",
    "virtualboxvm",
    "qemu-system-x86_64",
    "onedrive",
    "dropbox",
    "googledrivefs",
    "iclouddrive",
    "megasync",
    "nextcloud",
    "syncthing",
    "bztransmit64",
    "qbittorrent",
    "transmission-qt",
    "steam",
    "steamwebhelper",
    "epicgameslauncher",
    "eadesktop",
    "eabackgroundservice",
    "battle.net",
    "upc",
    "galaxyclient",
];
/// Where programs are typed or built. Without the console programs, see `apps::runs_others`.
const WORKSHOPS: [&str; 14] = [
    "windowsterminal",
    "wezterm-gui",
    "alacritty",
    "conemu64",
    "mintty",
    "code",
    "cursor",
    "devenv",
    "idea64",
    "rider64",
    "clion64",
    "pycharm64",
    "goland64",
    "studio64",
];

fn stem(path: &str) -> String {
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file
        .rsplit_once('.')
        .filter(|f| f.1.eq_ignore_ascii_case("exe"));
    stem.map_or(file, |f| f.0).to_lowercase()
}

fn has_folder(path: &str, names: &[&str]) -> bool {
    let folder = path.rsplit_once('\\').map_or("", |p| p.0);
    let mut parts = folder.split('\\');
    parts.any(|part| names.iter().any(|n| part.eq_ignore_ascii_case(n)))
}

// lang: no
/// A folder from which no program is meant to run for long.
pub(super) fn odd_place(path: &str) -> bool {
    has_folder(path, &["Temp", "Tmp", "Downloads"]) || apps::under(path, apps::windows_dir())
}

/// Any program of the user can write here, and few people ever look.
fn hidden_place(path: &str) -> bool {
    odd_place(path) || has_folder(path, &["AppData", "ProgramData", "Public"]) // lang: no
}

pub(super) fn unsigned(meta: &AppMeta) -> bool {
    matches!(meta.sign, Sign::None | Sign::Bad)
}

/// Windows, what protects the PC, Task Control, and what somebody is just building. Never told.
pub(super) fn spared(meta: &AppMeta) -> bool {
    guard_of(meta, false).is_some()
        || apps::kind(meta, false) == AppKind::Windows
        // Not checked yet, so nobody knows whether it is.
        || (meta.sign == Sign::Unknown && apps::under(&meta.path, apps::windows_dir()))
        || (meta.sign != Sign::Valid
            && has_folder(&meta.path, &["debug", "release", "target"])
            && !hidden_place(&meta.path))
}

fn busy(meta: &AppMeta) -> bool {
    // A name proves nothing, least of all where anybody can put a file.
    BUSY.contains(&&*stem(&meta.path)) && (meta.sign == Sign::Valid || !hidden_place(&meta.path))
}

pub(super) fn workshop(path: &str) -> bool {
    apps::runs_others(path) || WORKSHOPS.contains(&&*stem(path))
}

/// Seen first within two days, by somebody who has been here for longer than that.
pub(super) fn is_new(meta: &AppMeta, from: Option<i64>, now: i64) -> bool {
    let first = if meta.first_seen == 0 {
        now
    } else {
        meta.first_seen
    };
    (now - first).abs() < KNOWN && from.is_some_and(|from| first >= from + KNOWN)
}

// ----- What is usual -----

#[derive(Clone, Copy, Debug)]
struct Most {
    day: i32,
    cpu: u32,
    write: u32,
    sent: u32,
    mem: u32,
}

/// The most each app did in 5 minutes, for each of the last 14 days.
#[derive(Default)]
pub(super) struct Usual {
    apps: HashMap<u32, Vec<Most>>,
    /// Days on which it was known what apps send.
    net: HashSet<i32>,
}

fn day(t: i64) -> i32 {
    i32::try_from(t.div_euclid(DAY)).unwrap_or(0)
}

impl Usual {
    /// The app list of a row of the history that covers `secs` seconds.
    pub fn add(&mut self, t: i64, secs: u32, entries: &[Entry]) {
        let (day, secs) = (day(t), u64::from(secs.max(1)));
        let small = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
        let rate = |v: u64| small(v / 1024 / secs);
        for e in entries {
            let days = self.apps.entry(e.id).or_default();
            let at = days.iter().position(|d| d.day == day);
            let at = at.unwrap_or_else(|| {
                days.push(Most {
                    day,
                    cpu: 0,
                    write: 0,
                    sent: 0,
                    mem: 0,
                });
                days.len() - 1
            });
            let d = &mut days[at];
            d.cpu = d.cpu.max(small(e.v[A_CPU]));
            d.write = d.write.max(rate(e.v[A_DISK_W]));
            d.sent = d.sent.max(rate(e.v[A_NET_TX]));
            d.mem = d.mem.max(small(e.v[A_MEM]));
            if e.v[A_NET_TX] > 0 {
                self.net.insert(day);
            }
        }
    }

    pub fn trim(&mut self, now: i64) {
        let from = day(now - DAYS * DAY);
        self.net.retain(|d| *d >= from);
        self.apps.retain(|_, days| {
            days.retain(|d| d.day >= from);
            !days.is_empty()
        });
    }

    /// `None`: the app is not known for long enough.
    fn most(&self, app: u32, cause: Cause, now: i64) -> Option<u64> {
        let (from, to) = (day(now - DAYS * DAY), day(now));
        let days = self.apps.get(&app)?.iter();
        let days = days.filter(|d| (from..=to).contains(&d.day));
        let days = days.filter(|d| cause != Cause::Upload || self.net.contains(&d.day));
        let (mut n, mut first, mut most) = (0, i32::MAX, 0);
        for d in days {
            n += 1;
            first = first.min(d.day);
            most = most.max(match cause {
                Cause::Cpu => d.cpu,
                Cause::Disk => d.write,
                Cause::Upload => d.sent,
                _ => d.mem,
            });
        }
        (n >= 2 && first <= day(now - KNOWN)).then_some(u64::from(most))
    }
}

// ----- What goes on -----

/// An app that is busy, from half the floor on.
struct Load {
    since: i64,
    minutes: u32,
    last: [u64; SPAN],
    sum: u64,
    /// What it read and received meanwhile.
    read: u64,
    down: u64,
    low: u32,
    /// As it was when this began: later this would be part of it.
    usual: Option<u64>,
    worked: bool,
    /// When it was told or brought up to date.
    told: Option<i64>,
    /// Never told while it lasts.
    spared: bool,
}

impl Load {
    fn new(t: i64, usual: Option<u64>) -> Load {
        Load {
            since: t - MINUTE,
            minutes: 0,
            last: [0; SPAN],
            sum: 0,
            read: 0,
            down: 0,
            low: 0,
            usual,
            worked: false,
            told: None,
            spared: false,
        }
    }

    fn add(&mut self, v: u64, u: &Use) {
        self.last[self.minutes as usize % SPAN] = v;
        self.minutes += 1;
        self.sum += v;
        self.read += u.read;
        self.down += u.down;
    }

    /// Of the last minutes.
    fn now(&self) -> u64 {
        let n = (self.minutes as usize).clamp(1, SPAN);
        self.last[..n].iter().sum::<u64>() / n as u64
    }

    fn mean(&self) -> u64 {
        self.sum / u64::from(self.minutes.max(1))
    }
}

/// How the memory of an app goes up.
struct Growth {
    since: i64,
    start: u64,
    /// The least in the step that runs, and in the one before.
    low: u64,
    before: u64,
    minutes: u32,
    steps: u32,
    largest: u64,
    peak: u64,
    told: Option<i64>,
}

impl Growth {
    fn new(t: i64, mem: u64) -> Growth {
        Growth {
            since: t,
            start: mem,
            low: u64::MAX,
            before: mem,
            minutes: 0,
            steps: 0,
            largest: 0,
            peak: mem,
            told: None,
        }
    }

    /// True at the end of a step that went up like those before it.
    fn add(&mut self, t: i64, mem: u64) -> bool {
        self.low = self.low.min(mem);
        self.peak = self.peak.max(mem);
        self.minutes += 1;
        if self.minutes < STEP {
            return false;
        }
        let (low, before) = (self.low, self.before);
        (self.low, self.minutes, self.before) = (u64::MAX, 0, low);
        if low < before + (2 * MB).max(before / 1000) {
            // It rests or gives some back: healthy programs do.
            (self.since, self.start, self.steps, self.largest) = (t, low, 0, 0);
            return false;
        }
        self.steps += 1;
        self.largest = self.largest.max(low - before);
        true
    }
}

#[derive(Default)]
struct Heat {
    minutes: u32,
    cool: u32,
    /// The alert: its key.
    told: Option<String>,
}

#[derive(Default)]
struct Placed {
    minutes: u32,
    done: bool,
}

#[derive(Default)]
pub(super) struct Rules {
    pub usual: Usual,
    /// All of the history has been read.
    pub ready: bool,
    loads: HashMap<(u32, Cause), Load>,
    growths: HashMap<u32, Growth>,
    heats: HashMap<String, Heat>,
    placed: HashMap<u32, Placed>,
    /// Minutes with nearly no memory left, and the app that was told for it, by its key.
    full: u32,
    full_told: Option<String>,
    at: HashMap<u32, usize>,
}

fn about(meta: &AppMeta, app: u32, cause: Cause, t: i64) -> Found {
    let mut f = Found::new(cause, &meta.path, &meta.name, t);
    f.app = Some(app);
    f.path = Some(meta.path.clone());
    if unsigned(meta) {
        f.level = Level::Suspicious;
    }
    f
}

// The facts are stored in English: `lang::stored` shows them.
// lang: no
/// Who made it and where it is, for those who want to look.
pub(super) fn file_facts(f: &mut Found, meta: &AppMeta) {
    let by = match unsigned(meta) {
        true => "Not known: it has no signature",
        false => meta.by(),
    };
    if !by.is_empty() {
        f.fact("Made by", by);
    }
    f.fact("File", &meta.path);
}

fn goes_on(cause: Cause, key: &str, t: i64, live: bool) -> Found {
    Found {
        n: 0,
        live,
        ..Found::new(cause, key, "", t)
    }
}

impl Rules {
    pub fn minute(&mut self, m: &Minute, w: &impl World) -> Vec<Found> {
        self.at.clear();
        self.at
            .extend(m.apps.iter().enumerate().map(|(i, u)| (u.app, i)));
        let mut out = Vec::new();
        self.loads(m, w, &mut out);
        self.memory(m, w, &mut out);
        self.full(m, w, &mut out);
        self.heat(m, w, &mut out);
        self.places(m, w, &mut out);
        out
    }

    /// Nobody knows what comes next, as before a sleep: everything ends at `t`.
    pub fn rest(&mut self, t: i64, w: &impl World) -> Vec<Found> {
        let mut out = Vec::new();
        let key = |app: u32| w.meta(app).map(|m| m.path);
        for ((app, cause), _) in self.loads.drain().filter(|l| l.1.told.is_some()) {
            out.extend(key(app).map(|k| goes_on(cause, &k, t, false)));
        }
        for (app, _) in self.growths.drain().filter(|g| g.1.told.is_some()) {
            out.extend(key(app).map(|k| goes_on(Cause::Memory, &k, t, false)));
        }
        out.extend(
            self.full_told
                .take()
                .map(|k| goes_on(Cause::Memory, &k, t, false)),
        );
        let heats = self.heats.drain().filter_map(|h| h.1.told);
        out.extend(heats.map(|k| goes_on(Cause::Hot, &k, t, false)));
        self.full = 0;
        out
    }

    fn loads(&mut self, m: &Minute, w: &impl World, out: &mut Vec<Found>) {
        // 80% of one processor, if that is less than the floor of the whole PC.
        let stuck = (8000 / u64::from(m.cores.max(1))).min(CPU);
        let bars = [
            (Cause::Cpu, CPU, stuck),
            (Cause::Disk, WRITE, WRITE),
            (Cause::Upload, SENT, SENT),
        ];
        let value = |u: &Use, cause| match cause {
            Cause::Cpu => u.cpu,
            Cause::Disk => u.write,
            _ => u.up,
        };
        if self.ready {
            for u in m.apps {
                for (cause, _, floor) in bars {
                    if value(u, cause) >= floor / 2 && !self.loads.contains_key(&(u.app, cause)) {
                        let usual = self.usual.most(u.app, cause, m.t);
                        self.loads.insert((u.app, cause), Load::new(m.t, usual));
                    }
                }
            }
        }
        let at = &self.at;
        self.loads.retain(|&(app, cause), l| {
            if cause == Cause::Upload && !m.net {
                return true;
            }
            let Some(&(_, high, floor)) = bars.iter().find(|b| b.0 == cause) else {
                return false;
            };
            let none = Use {
                app,
                ..Use::default()
            };
            let u = at.get(&app).map_or(&none, |&i| &m.apps[i]);
            let v = value(u, cause);
            if v < floor / 2 {
                l.low += 1;
                if l.low < LOW {
                    return true;
                }
                if l.told.is_some() {
                    if let Some(meta) = w.meta(app) {
                        let t = m.t - i64::from(l.low) * MINUTE;
                        let mut f = goes_on(cause, &meta.path, t, false);
                        load_facts(&mut f, l, &meta);
                        out.push(f);
                    }
                }
                return false;
            }
            l.low = 0;
            l.add(v, u);
            if l.spared {
                return true;
            }
            if let Some(told) = &mut l.told {
                if m.t - *told >= STILL {
                    *told = m.t;
                    if let Some(meta) = w.meta(app) {
                        let mut f = goes_on(cause, &meta.path, m.t, true);
                        f.value = Some(l.now());
                        load_facts(&mut f, l, &meta);
                        out.push(f);
                    }
                }
                return true;
            }
            let now = l.now();
            let much = l.minutes >= SPAN as u32 && now >= high;
            let long = l.minutes >= LONG && now >= floor && l.mean() >= floor;
            let far = match l.usual {
                Some(usual) => now >= FAR * usual,
                None => l.minutes >= NEW,
            };
            if !((much || long) && far) {
                return true;
            }
            let Some(meta) = w.meta(app) else {
                return true;
            };
            if spared(&meta) || busy(&meta) {
                l.spared = true;
                return true;
            }
            let worked = w.worked(app);
            l.worked |= worked.is_some_and(|at| at >= l.since - WORKED);
            let lately = worked.is_some_and(|at| at >= m.t - WORKED);
            if lately || (l.worked && w.window(app)) {
                return true;
            }
            let odd = unsigned(&meta) && hidden_place(&meta.path);
            if l.usual.is_none() && !(odd && is_new(&meta, w.from(), m.t) && !w.window(app)) {
                return true;
            }
            // Writes what it receives: a download. A signed program that writes what it reads makes
            // a copy; one that nobody has signed may be locking the files of the user away.
            let written = l.sum;
            let copies = l.read * 2 >= written && meta.sign == Sign::Valid;
            if cause == Cause::Disk && (l.down * 5 >= written || copies) {
                return true;
            }
            l.told = Some(m.t);
            let mut f = about(&meta, app, cause, l.since);
            (f.last, f.live, f.value, f.usual) = (m.t, true, Some(now), l.usual);
            load_facts(&mut f, l, &meta);
            out.push(f);
            true
        });
    }

    fn memory(&mut self, m: &Minute, w: &impl World, out: &mut Vec<Found>) {
        let Some((_, total)) = m.mem else {
            return;
        };
        for u in m.apps.iter().filter(|u| u.mem >= GROWS_FROM) {
            self.growths
                .entry(u.app)
                .or_insert_with(|| Growth::new(m.t, u.mem));
        }
        let (at, usual, ready) = (&self.at, &self.usual, self.ready);
        self.growths.retain(|&app, g| {
            let mem = at.get(&app).map_or(0, |&i| m.apps[i].mem);
            if let Some(told) = &mut g.told {
                // Until it has given a good part back.
                let over = mem < g.peak / 5 * 4;
                g.peak = g.peak.max(mem);
                if over || m.t - *told >= STILL {
                    *told = m.t;
                    if let Some(meta) = w.meta(app) {
                        let mut f = goes_on(Cause::Memory, &meta.path, m.t, !over);
                        f.value = (!over).then_some(mem);
                        out.push(f);
                    }
                }
                return !over;
            }
            if mem < GROWS_FROM {
                return false;
            }
            if !g.add(m.t, mem) {
                return true;
            }
            let (now, grown) = (g.before, g.before - g.start);
            if g.steps < STEPS
                || now < GB
                || now * 10 < total
                || grown < (300 * MB).max(now / 5)
                // One jump, as when a file is opened, is no growth.
                || g.largest * 2 > grown
            {
                return true;
            }
            let known = usual.most(app, Cause::Memory, m.t).filter(|_| ready);
            let (Some(meta), worked) = (w.meta(app), w.worked(app)) else {
                return true;
            };
            let used = worked.is_some_and(|at| at >= g.since - WORKED);
            let far = match known {
                Some(most) => now * 2 >= most * 3,
                None => true,
            };
            // Who works in a program fills it. That takes more to be told, and something to compare.
            let sure = match (known, used) {
                (Some(_), false) => true,
                (None, true) => false,
                _ => g.steps >= STEPS_IN_USE && now * 4 >= total,
            };
            if !far || !sure || spared(&meta) || busy(&meta) {
                return true;
            }
            g.told = Some(m.t);
            let mut f = about(&meta, app, Cause::Memory, g.since);
            (f.last, f.live, f.value, f.usual) = (m.t, true, Some(mem), Some(g.start));
            f.fact("For", text::span(m.t - g.since)); // lang: no
            f.fact("Share of the PC", format!("{}%", mem * 100 / total.max(1))); // lang: no
            file_facts(&mut f, &meta);
            out.push(f);
            true
        });
    }

    /// The PC has nearly no memory left.
    fn full(&mut self, m: &Minute, w: &impl World, out: &mut Vec<Found>) {
        let Some((used, total)) = m.mem.filter(|m| m.1 > 0) else {
            return;
        };
        if used * 100 < total * 90 {
            self.full = 0;
            let told = self.full_told.take();
            out.extend(told.map(|key| goes_on(Cause::Memory, &key, m.t, false)));
            return;
        }
        if used * 100 < total * 95 {
            self.full = 0;
            return;
        }
        self.full += 1;
        if self.full != FULL_FOR || self.full_told.is_some() {
            return;
        }
        let mut most: Vec<&Use> = m.apps.iter().filter(|u| u.mem * 10 >= total).collect();
        most.sort_by_key(|u| std::cmp::Reverse(u.mem));
        let most = most.into_iter().find_map(|u| {
            let meta = w.meta(u.app).filter(|meta| !spared(meta))?;
            Some((u, meta))
        });
        // Nothing large runs: there is nobody to name.
        let Some((u, meta)) = most else {
            return;
        };
        if self.growths.get(&u.app).is_some_and(|g| g.told.is_some()) {
            return;
        }
        let mut f = about(&meta, u.app, Cause::Memory, m.t);
        (f.level, f.live, f.value) = (Level::Suspicious, true, Some(u.mem));
        f.fact("Free", format!("{}%", 100 - (used * 100 / total).min(100))); // lang: no
        file_facts(&mut f, &meta);
        self.full_told = Some(f.key.clone());
        out.push(f);
    }

    fn heat(&mut self, m: &Minute, w: &impl World, out: &mut Vec<Found>) {
        for temp in m.temps {
            let h = self.heats.entry(temp.key.clone()).or_default();
            if temp.value < temp.limit {
                h.minutes = 0;
                h.cool = if temp.value + 50 < temp.limit {
                    h.cool + 1
                } else {
                    0
                };
                if h.cool >= 2 {
                    let told = h.told.take();
                    out.extend(told.map(|key| goes_on(Cause::Hot, &key, m.t, false)));
                }
                continue;
            }
            (h.minutes, h.cool) = (h.minutes + 1, 0);
            if h.minutes < HOT_FOR || h.told.is_some() {
                continue;
            }
            // The app that causes it, if there is one and not twenty.
            let most = temp.of.and_then(|of| {
                m.apps
                    .iter()
                    .max_by_key(|u| of(u))
                    .filter(|u| of(u) >= 1000)
            });
            let meta = most.and_then(|u| Some((u.app, w.meta(u.app)?)));
            let meta = meta.filter(|(_, meta)| !spared(meta));
            let path = meta.as_ref().map_or("", |(_, meta)| &meta.path);
            let mut f = Found::new(
                Cause::Hot,
                &format!("{}|{path}", temp.key),
                &temp.name,
                m.t - i64::from(h.minutes) * MINUTE,
            );
            (f.level, f.live, f.last) = (Level::Suspicious, true, m.t);
            (f.value, f.usual) = (Some(temp.value), Some(temp.limit));
            f.fact("For", text::span(f.last - f.first)); // lang: no
            if let Some((app, meta)) = meta {
                f.app = Some(app);
                f.path = Some(meta.path.clone());
                f.fact("Used most by", &meta.name); // lang: no
            }
            h.told = Some(f.key.clone());
            out.push(f);
        }
    }

    /// New, unsigned, without a window, and running on from a folder for passing things.
    fn places(&mut self, m: &Minute, w: &impl World, out: &mut Vec<Found>) {
        for u in m.apps {
            let p = self.placed.entry(u.app).or_default();
            if p.done {
                continue;
            }
            p.minutes += 1;
            let Some(meta) = w.meta(u.app) else {
                continue;
            };
            if meta.sign == Sign::Unknown && meta.path.contains('\\') {
                continue; // not checked yet
            }
            if !unsigned(&meta)
                || !odd_place(&meta.path)
                || guard_of(&meta, false).is_some()
                || !is_new(&meta, w.from(), m.t)
                || w.typed(u.app, m.t - WORKED)
            {
                p.done = true;
                continue;
            }
            if p.minutes < PLACE_FOR || w.window(u.app) {
                continue;
            }
            p.done = true;
            let mut f = about(&meta, u.app, Cause::Unsafe, m.t);
            f.fact("Runs", text::HIDDEN); // lang: no
            f.fact("Place", place_name(&meta.path)); // lang: no
            file_facts(&mut f, &meta);
            out.push(f);
        }
    }
}

// lang: no
pub(super) fn place_name(path: &str) -> &'static str {
    if has_folder(path, &["Downloads"]) {
        "The folder for downloads"
    } else if has_folder(path, &["Temp", "Tmp"]) {
        "A folder for temporary files"
    } else {
        "The folder of Windows"
    }
}

// lang: no
fn load_facts(f: &mut Found, l: &Load, meta: &AppMeta) {
    f.fact("For", text::span(i64::from(l.minutes) * MINUTE));
    if l.usual.is_none() {
        f.fact("New", "Not seen before on this PC");
    }
    file_facts(f, meta);
}
