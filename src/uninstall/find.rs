//! What an app left behind: noted before it goes, searched for afterwards.
//!
//! A wrong find with a tick is the worst this can do: in doubt it is `Probably`, never `Sure`.
//! Nothing here goes through a link or to the network, and nothing is changed.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::guard::{is_claimed, is_gone, Named, Place, World};
use super::{list, App, Class, Find, Hive, Notes, Origin, What};
use crate::facts::{self, Sign};
use crate::lang;
use crate::reg::{self, Root};
use crate::system::{services, startup};
use crate::uninstall::run::Desk;

const APP_PATHS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const RUN_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";

/// The whole search, and the size of one find, take no longer than this.
const ALL: Duration = Duration::from_secs(60);
const ONE: Duration = Duration::from_secs(10);
/// Files counted for one size.
const COUNTED: u32 = 200_000;
/// Names looked at in one folder.
const LISTED: usize = 20_000;
const REPARSE_POINT: u32 = 0x400;

/// Names that many things have. A match of one of them alone is never sure.
const WORDS: &[&str] = &[
    "app",
    "apps",
    "backup",
    "browser",
    "cache",
    "client",
    "code",
    "common",
    "config",
    "data",
    "desktop",
    "driver",
    "drivers",
    "files",
    "game",
    "games",
    "helper",
    "host",
    "install",
    "installer",
    "launcher",
    "local",
    "manager",
    "media",
    "music",
    "player",
    "program",
    "programs",
    "server",
    "service",
    "setup",
    "shared",
    "software",
    "studio",
    "support",
    "system",
    "temp",
    "tools",
    "update",
    "updater",
    "user",
    "video",
    "web",
    "windows",
    // Programs that many apps bring along.
    "crashhandler",
    "crashpadhandler",
    "crashreporter",
    "elevate",
    "ffmpeg",
    "ffprobe",
    "java",
    "javaw",
    "node",
    "python",
    "pythonw",
    "squirrel",
    "uninstall",
    "uninstaller",
];

/// Words of a maker's name that only say what kind of company it is.
const LEGAL: &[&str] = &[
    "inc",
    "incorporated",
    "ltd",
    "limited",
    "gmbh",
    "llc",
    "corp",
    "corporation",
    "co",
];

/// What is known of an app while it is still there.
#[derive(Clone, Default, Debug)]
pub struct Traces {
    app: Option<App>,
    /// The uninstaller or icon program really lies in the app's folder, which is known to be that.
    proven: bool,
    /// Stems of the programs in the folder, in lower case.
    programs: Vec<String>,
    signer: Option<String>,
    /// Entries, services and shortcuts that start something in the folder, and what.
    starts: Vec<(What, PathBuf)>,
    missed: Vec<String>,
}

type Keys = Box<dyn Fn(&Hive, &str) -> Option<Vec<String>>>;
type Bare = Box<dyn Fn(&Hive, &str) -> bool>;

/// What is read from Windows besides the files, so that tests can make it up.
struct Pc {
    sid: Option<String>,
    /// The apps that are installed now.
    apps: Vec<App>,
    /// Everything that starts a program, and which.
    starts: Vec<(What, Option<PathBuf>)>,
    /// The keys below a key; `None` if it could not be read.
    keys: Keys,
    /// A key with no key and no value in it.
    bare: Bare,
    /// The name in a program's valid signature.
    signer: fn(&Path) -> Option<String>,
    /// The installed apps could not be read.
    blind: bool,
    missed: Vec<String>,
}

/// To be called before the uninstaller runs.
pub fn note(app: &App, world: &World) -> Traces {
    note_with(app, &Pc::read(world))
}

/// What is left of it. Everything passed `World::may_offer` or `World::may_offer_key`.
pub fn search(traces: &Traces, world: &World) -> (Vec<Find>, Notes) {
    let may = |what: &What| world.may_remove(what).is_ok();
    search_with(traces, world, &Pc::read(world), &may)
}

fn note_with(app: &App, pc: &Pc) -> Traces {
    let mut traces = Traces {
        app: Some(app.clone()),
        missed: pc.missed.clone(),
        ..Traces::default()
    };
    // What a package brings, Windows removes with it.
    let Some(folder) = app
        .folder
        .as_deref()
        .filter(|_| app.origin != Origin::Store)
    else {
        return traces;
    };
    let uninstaller = match &app.how {
        super::How::Command(c) => startup::file_of(c),
        _ => None,
    };
    traces.proven = [uninstaller.as_deref(), app.icon.as_deref()]
        .into_iter()
        .flatten()
        .any(|p| within(p, folder))
        && is_claimed(app, folder);
    let programs = programs(folder);
    traces.signer = programs.iter().take(5).find_map(|p| (pc.signer)(p));
    traces.programs = programs
        .iter()
        .filter_map(|p| p.file_stem())
        .map(|s| s.to_string_lossy().to_lowercase())
        .collect();
    traces.starts = pc
        .starts
        .iter()
        .filter_map(|(what, p)| Some((what.clone(), p.clone()?)))
        .filter(|(_, p)| within(p, folder))
        .collect();
    traces
}

/// How the names of an app and of the others compare.
struct Names {
    /// Ours, folded.
    products: Vec<String>,
    /// Those that only the folder gave, which nothing proves to be the app's.
    claimed: Vec<String>,
    makers: Vec<String>,
    /// Of the other apps that are installed.
    others: HashSet<String>,
    other_makers: HashSet<String>,
}

impl Names {
    fn new(app: &App, traces: &Traces, world: &World, pc: &Pc) -> Names {
        let mut all = products(&app.name, &app.publisher);
        let mut claimed = Vec::new();
        let folder = app.folder.as_deref().and_then(Path::file_name);
        let folder = folder.map(|n| fold(&n.to_string_lossy()));
        if let Some(n) = folder.filter(|n| searched(n) && !WORDS.contains(&n.as_str())) {
            if !all.contains(&n) {
                if !traces.proven {
                    claimed.push(n.clone());
                }
                all.push(n);
            }
        }

        let mut makers = makers(&app.publisher);
        // The folder above the app's, unless that is one that all share.
        let above = app.folder.as_deref().and_then(Path::parent);
        let above = above.filter(|p| {
            p.parent().is_some() && !world.places.iter().any(|(_, place)| same(place, p))
        });
        let above = above.and_then(Path::file_name);
        let above = above.map(|n| fold(&n.to_string_lossy()));
        makers.extend(above.filter(|n| searched(n) && !WORDS.contains(&n.as_str())));

        let rest = pc.apps.iter().filter(|a| a.id != app.id);
        let mut others: HashSet<String> = HashSet::new();
        let mut other_makers = HashSet::new();
        for a in rest {
            others.extend(products(&a.name, &a.publisher));
            other_makers.extend(self::makers(&a.publisher));
        }
        others.extend(world.names.iter().flat_map(|n| self::products(n, "")));
        Names {
            products: all,
            claimed,
            makers,
            others,
            other_makers,
        }
    }

    fn maker(&self, name: &str) -> bool {
        self.makers.iter().any(|m| m == name) || self.other_makers.contains(name)
    }

    /// Long and rare enough to be sure of, and nobody else's.
    fn distinctive(&self, name: &str) -> bool {
        name.chars().count() >= 5
            && name.chars().any(char::is_alphabetic)
            && !WORDS.contains(&name)
            && !name.starts_with("unins")
            && !self.maker(name)
            && !self.others.contains(name)
    }

    fn product(&self, name: &str) -> bool {
        self.products.iter().any(|p| p == name)
    }

    /// The name begins with one of ours, and is no other app's.
    fn starts(&self, name: &str) -> bool {
        self.products.iter().any(|p| {
            name.len() > p.len()
                && name.starts_with(p.as_str())
                && self.distinctive(p)
                && !self
                    .others
                    .iter()
                    .any(|o| o.len() > p.len() && name.starts_with(o.as_str()))
        })
    }
}

/// In lower case, only letters and digits.
fn fold(s: &str) -> String {
    let kept = s.chars().filter(|c| c.is_alphanumeric());
    kept.flat_map(char::to_lowercase).collect()
}

/// Names under 4 letters are not searched for.
fn searched(name: &str) -> bool {
    name.chars().count() >= 4 && name.chars().any(char::is_alphabetic)
}

/// What the app may be called on disk: its name without version and the like, and that without
/// the maker's first word.
fn products(name: &str, publisher: &str) -> Vec<String> {
    let mut plain = String::new();
    let mut rest = name;
    // Brackets that say which build it is go; others, such as "(Preview)", are part of the name.
    while let Some((before, after)) = rest.split_once('(') {
        let Some((inside, after)) = after.split_once(')') else {
            break;
        };
        plain += before;
        if !inside.split([' ', ',']).all(build_word) {
            plain += &format!("({inside})");
        }
        rest = after;
    }
    plain += rest;
    let words: Vec<&str> = plain
        .split_whitespace()
        .filter(|w| !build_word(w))
        .collect();
    let first = publisher.split_whitespace().next().map(fold);
    let mut names = vec![fold(&words.concat())];
    if words.len() > 1 && first.is_some_and(|f| f == fold(words[0])) {
        names.push(fold(&words[1..].concat()));
    }
    names.retain(|n| searched(n));
    names
}

/// A word that names a version, a processor or a language.
fn build_word(word: &str) -> bool {
    let w = word.trim_matches([',', '-']).to_ascii_lowercase();
    let version = w.strip_prefix('v').unwrap_or(&w);
    let version = version.contains('.')
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.');
    let language = w.len() == 5
        && w.as_bytes()[2] == b'-'
        && w.bytes()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_lowercase());
    let processor = [
        "", "x64", "x86", "64-bit", "32-bit", "64bit", "32bit", "arm64", "version",
    ];
    version || language || processor.contains(&w.as_str())
}

/// The maker without what kind of company it is, and its first word.
fn makers(publisher: &str) -> Vec<String> {
    let words = publisher.split([' ', ',']).map(fold);
    let words: Vec<String> = words
        .filter(|w| !w.is_empty() && !LEGAL.contains(&w.as_str()))
        .collect();
    let mut names = vec![words.concat()];
    names.extend(words.first().cloned());
    names.retain(|n| searched(n) && !WORDS.contains(&n.as_str()));
    names.dedup();
    names
}

/// In lower case, without a `\` at the end.
fn low(path: &Path) -> String {
    let text = path.to_string_lossy().to_lowercase();
    text.trim_end_matches('\\').to_string()
}

fn same(a: &Path, b: &Path) -> bool {
    low(a) == low(b)
}

/// `path` is `folder` or in it.
fn within(path: &Path, folder: &Path) -> bool {
    let (path, folder) = (low(path), low(folder));
    path.strip_prefix(&folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// What is in a folder, without links, junctions and placeholders of the cloud. `None`: it could
/// not be read; a folder that is not there is empty.
fn listed(folder: &Path) -> Option<Vec<(String, PathBuf, fs::Metadata)>> {
    let entries = match fs::read_dir(folder) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let found = entries.take(LISTED).filter_map(|e| {
        let e = e.ok()?;
        let meta = e.metadata().ok()?;
        let plain = meta.file_attributes() & REPARSE_POINT == 0;
        plain.then(|| (e.file_name().to_string_lossy().into_owned(), e.path(), meta))
    });
    Some(found.collect())
}

/// The programs in an app's folder, two folders deep, the nearest first.
fn programs(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![(folder.to_path_buf(), 0)];
    let (mut at, mut seen) = (0, 0);
    while at < folders.len() && found.len() < 50 && seen < LISTED {
        let (folder, depth) = folders[at].clone();
        at += 1;
        for (name, path, meta) in listed(&folder).unwrap_or_default() {
            seen += 1;
            if meta.is_dir() && depth < 2 {
                folders.push((path, depth + 1));
            } else if meta.is_file() && name.to_ascii_lowercase().ends_with(".exe") {
                found.push(path);
            }
        }
    }
    found
}

/// Bytes in a file or folder. False: it was not all counted.
fn size(path: &Path, until: Instant) -> (u64, bool) {
    let until = until.min(Instant::now() + ONE);
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (0, false);
    };
    if !meta.is_dir() {
        return (meta.len(), true);
    }
    let (mut bytes, mut files, mut all) = (0u64, 0, true);
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if files >= COUNTED || Instant::now() >= until {
            return (bytes, false);
        }
        let Some(inside) = listed(&folder) else {
            all = false;
            continue;
        };
        all &= inside.len() < LISTED;
        for (_, path, meta) in inside {
            if meta.is_dir() {
                folders.push(path);
            } else {
                files += 1;
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (bytes, all)
}

struct Search<'a> {
    app: &'a App,
    names: Names,
    pc: &'a Pc,
    traces: &'a Traces,
    found: Vec<(What, Class, String)>,
    notes: Notes,
    until: Instant,
}

const SIMILAR: &str = n!("Has a similar name");

impl Search<'_> {
    fn add(&mut self, what: What, class: Class, why: impl Into<String>) {
        self.found.push((what, class, why.into()));
    }

    fn miss(&mut self, what: String) {
        if !self.notes.not_searched.contains(&what) {
            self.notes.not_searched.push(what);
        }
    }

    fn late(&mut self) -> bool {
        let late = Instant::now() >= self.until;
        if late {
            self.miss(t!("Not everything: the search took too long").into());
        }
        late
    }

    /// A folder or key directly in one of the places.
    fn by_name(&self, name: &str) -> Option<(Class, String)> {
        let n = &self.names;
        let app = &self.app.name;
        if n.product(name) {
            let sure = n.distinctive(name) && !n.claimed.iter().any(|c| c == name);
            return Some(match sure {
                true => (Class::Sure, tf!("Has exactly the name of {app}", app = app)),
                false => (Class::Probably, lang::get(SIMILAR).into()),
            });
        }
        if n.others.contains(name) {
            return None;
        }
        self.similar(name)
    }

    /// Not the app's name, but near it.
    fn similar(&self, name: &str) -> Option<(Class, String)> {
        let n = &self.names;
        let program = searched(name)
            && !WORDS.contains(&name)
            && !n.maker(name)
            && !n.others.contains(name)
            && self.traces.programs.iter().any(|p| fold(p) == name);
        (program || n.starts(name)).then(|| (Class::Probably, lang::get(SIMILAR).into()))
    }

    /// A folder or key in one of the app's maker.
    fn in_maker(&self, name: &str) -> Option<(Class, String)> {
        let n = &self.names;
        if n.product(name) {
            // Another app of that very name shares it.
            let sure = !n.others.contains(name) && !n.claimed.iter().any(|c| c == name);
            let class = if sure { Class::Sure } else { Class::Probably };
            let app = &self.app.name;
            return Some((class, tf!("Data of {app}, by maker and name", app = app)));
        }
        if n.others.contains(name) {
            return None;
        }
        self.similar(name)
    }
}

fn search_with(
    traces: &Traces,
    world: &World,
    pc: &Pc,
    may: &dyn Fn(&What) -> bool,
) -> (Vec<Find>, Notes) {
    let Some(app) = &traces.app else {
        return Default::default();
    };
    let mut s = Search {
        app,
        names: Names::new(app, traces, world, pc),
        pc,
        traces,
        found: Vec::new(),
        notes: Notes::default(),
        until: Instant::now() + ALL,
    };
    for missed in traces.missed.iter().chain(&pc.missed).chain(&world.unread) {
        s.miss(missed.clone());
    }
    // Without the other apps nothing tells whose a name is.
    if pc.blind {
        return (Vec::new(), s.notes);
    }
    s.entry();
    s.started();
    if app.origin == Origin::Store {
        s.package(world);
    } else {
        s.installed(world);
        if s.is_twice(world) {
            s.miss(tf!(
                "what another installation of {app} uses too",
                app = app.name
            ));
        } else {
            s.folders(world);
            s.keys();
            s.dumps(world);
        }
    }
    s.finish(may)
}

impl Search<'_> {
    /// The app is still there in another version or for another user: then nothing that is found by
    /// its name is only the one's that goes.
    fn is_twice(&self, world: &World) -> bool {
        let own = Named::new(&self.app.name, &self.app.publisher);
        let others = self.pc.apps.iter().filter(|a| a.id != self.app.id);
        let mut others = others.map(|a| Named::new(&a.name, &a.publisher));
        world.is_twice() || others.any(|other| own.is_also(&other))
    }

    /// Whether another installed app is there, or in it, or around it.
    fn shared(&self, folder: &Path) -> bool {
        let others = self.pc.apps.iter().filter(|a| a.id != self.app.id);
        let mut folders = others.filter_map(|a| a.folder.as_deref());
        folders.any(|f| within(f, folder) || within(folder, f))
    }

    fn folder(&mut self, path: PathBuf, class: Class, why: impl Into<String>) {
        if !self.shared(&path) {
            self.add(What::Folder(path), class, why);
        }
    }

    /// Its own entry, if it stayed although its uninstaller is gone.
    fn entry(&mut self) {
        let left = self.pc.apps.iter().find(|a| a.id == self.app.id);
        if !left.is_some_and(|a| a.how == super::How::Missing) {
            return;
        }
        let sid = self.pc.sid.as_deref();
        if self.app.origin == Origin::User && sid.is_none() {
            return;
        }
        if let Some((hive, key)) = self.app.entry(sid.unwrap_or_default()) {
            let why = tf!("{app}'s entry in the list of apps", app = self.app.name);
            self.add(What::Key(hive, key), Class::Sure, why);
        }
    }

    /// What was noted as starting its programs, is still there, and now starts nothing.
    fn started(&mut self) {
        let why = tf!(
            "Started a program of {app} that is gone",
            app = self.app.name
        );
        for (what, program) in &self.traces.starts {
            if self.pc.starts.iter().any(|(now, _)| now == what) && is_gone(program) {
                self.add(what.clone(), Class::Sure, why.clone());
            }
        }
    }

    fn installed(&mut self, world: &World) {
        let Some(folder) = self.app.folder.clone() else {
            return;
        };
        if !fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
            return;
        }
        let usual = world.places.iter().any(|(place, at)| {
            use Place::*;
            let apps = matches!(
                place,
                ProgramFiles | ProgramFiles32 | ProgramData | Local | LocalPrograms | Roaming
            );
            apps && within(&folder, at) && !same(&folder, at)
        });
        if usual && self.traces.proven {
            let why = tf!("{app} was installed here", app = self.app.name);
            self.folder(folder, Class::Sure, why);
        } else {
            self.folder(folder, Class::Probably, t!("Its entry names this folder"));
        }
    }

    fn folders(&mut self, world: &World) {
        use Place::*;
        for (place, base) in &world.places {
            if !matches!(
                place,
                ProgramFiles
                    | ProgramFiles32
                    | ProgramData
                    | Local
                    | LocalPrograms
                    | Roaming
                    | LocalLow
                    | Temp
            ) {
                continue;
            }
            if self.late() {
                return;
            }
            let Some(inside) = listed(base) else {
                self.miss(tf!("{file} could not be read", file = base.display()));
                continue;
            };
            for (name, path, meta) in inside {
                // One place lies in another: `Local\Temp`, `Local\Programs`.
                if !meta.is_dir() || world.places.iter().any(|(_, p)| same(p, &path)) {
                    continue;
                }
                let name = fold(&name);
                if *place == Temp {
                    if self.names.product(&name) && self.names.distinctive(&name) {
                        let why = tf!("Temporary files of {app}", app = self.app.name);
                        self.folder(path, Class::Sure, why);
                    }
                } else if self.names.maker(&name) {
                    self.maker_folder(&name, path);
                } else if let Some((class, mut why)) = self.by_name(&name) {
                    let similar = class == Class::Probably; // see `by_name`
                    if similar && self.names.starts(&name) && self.same_signer(&path) {
                        why = t!("Made by the same company").into();
                    }
                    self.folder(path, class, why);
                }
            }
        }
    }

    /// A maker's folder as a whole is never offered, unless nothing is in it.
    fn maker_folder(&mut self, name: &str, path: PathBuf) {
        let Some(inside) = listed(&path) else {
            self.miss(tf!("{file} could not be read", file = path.display()));
            return;
        };
        let ours = self.names.makers.iter().any(|m| m == name);
        let empty = fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none());
        if self.names.product(name) && !self.names.other_makers.contains(name) {
            self.folder(path, Class::Probably, lang::get(SIMILAR));
        } else if ours && empty {
            self.folder(path, Class::Probably, t!("An empty folder of its maker"));
        } else if ours {
            for (name, path, meta) in inside {
                if let Some((class, why)) = self.in_maker(&fold(&name)).filter(|_| meta.is_dir()) {
                    self.folder(path, class, why);
                }
            }
        }
    }

    fn same_signer(&self, folder: &Path) -> bool {
        let Some(signer) = &self.traces.signer else {
            return false;
        };
        let mut programs = programs(folder).into_iter().take(5);
        programs.any(|p| (self.pc.signer)(&p).as_ref() == Some(signer))
    }

    fn keys(&mut self) {
        /// Never offered, whatever their names.
        const WINDOWS: &[&str] = &[
            "classes",
            "clients",
            "microsoft",
            "odbc",
            "policies",
            "registeredapplications",
            "wow6432node",
        ];
        let mut places = vec![
            (Hive::Machine, "SOFTWARE"),
            (Hive::Machine, r"SOFTWARE\WOW6432Node"),
        ];
        let user = self.pc.sid.clone();
        places.extend(user.map(|sid| (Hive::User(sid), "Software"))); // lang: no
        for (hive, base) in places {
            if self.late() {
                return;
            }
            let Some(keys) = (self.pc.keys)(&hive, base) else {
                self.miss(t!("Part of the registry could not be read").into());
                continue;
            };
            for key in keys {
                let name = fold(&key);
                if WINDOWS.contains(&name.as_str()) {
                    continue;
                }
                let path = format!(r"{base}\{key}");
                if !self.names.maker(&name) {
                    if let Some((class, why)) = self.by_name(&name) {
                        self.add(What::Key(hive.clone(), path), class, why);
                    }
                    continue;
                }
                let ours = self.names.makers.contains(&name);
                if (self.pc.bare)(&hive, &path) {
                    if ours {
                        let why = t!("An empty key of its maker");
                        self.add(What::Key(hive.clone(), path), Class::Probably, why);
                    }
                } else if ours {
                    for child in (self.pc.keys)(&hive, &path).unwrap_or_default() {
                        if let Some((class, why)) = self.in_maker(&fold(&child)) {
                            let child = format!(r"{path}\{child}");
                            self.add(What::Key(hive.clone(), child), class, why);
                        }
                    }
                } else if self.names.product(&name) && !self.names.other_makers.contains(&name) {
                    self.add(
                        What::Key(hive.clone(), path),
                        Class::Probably,
                        lang::get(SIMILAR),
                    );
                }
            }
        }
    }

    fn dumps(&mut self, world: &World) {
        for (place, base) in &world.places {
            if *place != Place::CrashDumps {
                continue;
            }
            let Some(inside) = listed(base) else {
                self.miss(tf!("{file} could not be read", file = base.display()));
                continue;
            };
            for (name, path, meta) in inside {
                let name = name.to_lowercase();
                if !meta.is_file() || !name.ends_with(".dmp") {
                    continue;
                }
                let programs = &self.traces.programs;
                let Some(program) = programs
                    .iter()
                    .find(|p| name.starts_with(&format!("{p}.exe.")))
                    .map(|p| fold(p))
                    .filter(|p| self.names.distinctive(p))
                else {
                    continue;
                };
                // A program that is not named after the app may be one that others bring too.
                let named = self.names.products.iter();
                let named = named
                    .filter(|p| !WORDS.contains(&p.as_str()))
                    .any(|p| program.contains(p.as_str()) || p.contains(&program));
                let class = if named { Class::Sure } else { Class::Probably };
                let why = tf!("Crash report of {app}", app = self.app.name);
                self.add(What::File(path), class, why);
            }
        }
    }

    fn package(&mut self, world: &World) {
        let Some(family) = family(self.app) else {
            return;
        };
        let mut others = self.pc.apps.iter().filter(|a| a.id != self.app.id);
        if others.any(|a| self::family(a).as_ref() == Some(&family)) {
            return;
        }
        for (place, base) in &world.places {
            if *place != Place::Packages {
                continue;
            }
            let folder = base.join(&family);
            if fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
                self.add(
                    What::Folder(folder),
                    Class::Sure,
                    t!("Data of this Store app"),
                );
            }
        }
    }

    /// Leaves out what may not go and what another find holds already, and counts the sizes.
    fn finish(mut self, may: &dyn Fn(&What) -> bool) -> (Vec<Find>, Notes) {
        let mut found: Vec<(What, Class, String)> = Vec::new();
        // The sure ones first, so that of two the surer stays.
        let mut all = std::mem::take(&mut self.found);
        all.sort_by_key(|f| f.1 != Class::Sure);
        for f in all {
            if !found.iter().any(|g| g.0 == f.0) && may(&f.0) {
                found.push(f);
            }
        }
        let folders: Vec<(PathBuf, Class)> = found
            .iter()
            .filter_map(|f| match &f.0 {
                What::Folder(p) => Some((p.clone(), f.1)),
                _ => None,
            })
            .collect();
        found.retain(|(what, class, _)| {
            let (What::Folder(path) | What::File(path)) = what else {
                return true;
            };
            !folders.iter().any(|(folder, outer)| {
                !same(folder, path)
                    && within(path, folder)
                    && (*outer == Class::Sure || *class == Class::Probably)
            })
        });
        let mut short = false;
        let finds = found.into_iter().map(|(what, class, why)| {
            let size = match &what {
                What::Folder(p) | What::File(p) => {
                    let (bytes, all) = size(p, self.until);
                    short |= !all;
                    Some(bytes)
                }
                _ => None,
            };
            Find {
                ticked: class == Class::Sure,
                what,
                why,
                class,
                size,
            }
        });
        let finds = finds.collect();
        if short {
            self.miss(
                t!("Some folders were not counted to the end: they are larger than shown").into(),
            );
        }
        (finds, self.notes)
    }
}

/// `name_publisher` of a package, from `name_version_processor_resource_publisher`.
fn family(app: &App) -> Option<String> {
    let super::How::Package(full) = &app.how else {
        return None;
    };
    let name = full.split_once('_')?.0;
    let publisher = full.rsplit_once('_')?.1;
    let plain = |s: &str| !s.is_empty() && !s.contains(['\\', '/', ':', '.', ' ']);
    let plain = plain(publisher) && !name.is_empty() && !name.contains(['\\', '/', ':']);
    plain.then(|| format!("{name}_{publisher}"))
}

impl Pc {
    fn read(world: &World) -> Pc {
        let mut missed = Vec::new();
        let mut apps = Vec::new();
        let mut blind = false;
        // The user the world was read for. Empty: it was not read at all.
        let sid = Some(world.sid.clone()).filter(|s| !s.is_empty());
        match &sid {
            Some(sid) => {
                let desk = Desk {
                    sid: sid.clone(),
                    donors: Vec::new(),
                };
                for read in [list::registry(&desk), list::store(&desk)] {
                    match read {
                        Ok(found) => apps.extend(found),
                        Err(_) => blind = true,
                    }
                }
            }
            None => blind = true,
        }
        if blind {
            missed.push(t!("The list of installed apps could not be read").into());
        }
        Pc {
            starts: starts(world, sid.as_deref(), &mut missed),
            sid,
            apps,
            keys: Box::new(|hive, key| {
                let (root, key) = in_hive(hive, key);
                reg::subkeys(root, &key).ok()
            }),
            bare: Box::new(|hive, key| {
                let (root, key) = in_hive(hive, key);
                reg::subkeys(root, &key).is_ok_and(|k| k.is_empty())
                    && reg::values(root, &key).is_ok_and(|v| v.is_empty())
            }),
            signer: |path| {
                let facts = facts::read(&path.to_string_lossy());
                let valid = facts.sign == Sign::Valid && !facts.signer.is_empty();
                valid.then_some(facts.signer)
            },
            blind,
            missed,
        }
    }
}

fn in_hive(hive: &Hive, key: &str) -> (Root, String) {
    match hive {
        Hive::Machine => (Root::Machine, key.into()),
        Hive::User(sid) => (Root::Users, format!(r"{sid}\{key}")),
    }
}

/// Startup entries, App Paths, services and shortcuts, each with the program it starts.
fn starts(
    world: &World,
    sid: Option<&str>,
    missed: &mut Vec<String>,
) -> Vec<(What, Option<PathBuf>)> {
    let mut found = Vec::new();
    let user = sid.map(|s| Hive::User(s.into()));
    let mut run = vec![(Hive::Machine, RUN), (Hive::Machine, RUN_32)];
    run.extend(user.iter().map(|u| (u.clone(), RUN)));
    for (hive, key) in run {
        let (root, at) = in_hive(&hive, key);
        let Ok(names) = reg::values(root, &at) else {
            missed.push(t!("Startup entries could not be read").into());
            continue;
        };
        for name in names {
            let command = reg::text(root, &at, &name).ok().flatten();
            let program = command.and_then(|c| startup::file_of(&c));
            found.push((What::Value(hive.clone(), key.into(), name), program));
        }
    }
    for hive in [Some(Hive::Machine), user].into_iter().flatten() {
        let (root, at) = in_hive(&hive, APP_PATHS);
        for name in reg::subkeys(root, &at).unwrap_or_default() {
            let command = reg::text(root, &format!(r"{at}\{name}"), "").ok().flatten();
            let program = command.and_then(|c| startup::file_of(&c));
            let key = format!(r"{APP_PATHS}\{name}");
            found.push((What::Key(hive.clone(), key), program));
        }
    }
    match services::list() {
        Ok(all) => found.extend(
            all.into_iter()
                .filter(|s| !s.driver)
                .map(|s| (What::Service(s.id), startup::file_of(&s.path))),
        ),
        Err(_) => missed.push(t!("Services could not be read").into()),
    }
    shortcuts(world, &mut found);
    found
}

/// The `.lnk` files in the Start menus and on the desktops.
fn shortcuts(world: &World, found: &mut Vec<(What, Option<PathBuf>)>) {
    use Place::*;
    let _com = startup::Com::start();
    let mut folders: Vec<(PathBuf, u32)> = world
        .places
        .iter()
        .filter(|(p, _)| matches!(p, CommonMenu | CommonDesktop | Menu | Desktop))
        .map(|(_, at)| (at.clone(), 0))
        .collect();
    let mut seen = 0;
    while let Some((folder, depth)) = folders.pop() {
        for (name, path, meta) in listed(&folder).unwrap_or_default() {
            seen += 1;
            if seen > LISTED {
                return;
            }
            if meta.is_dir() && depth < 3 {
                folders.push((path, depth + 1));
            } else if meta.is_file() && name.to_ascii_lowercase().ends_with(".lnk") {
                let command = startup::link(&path).ok();
                let target = command.and_then(|c| {
                    let target = c.strip_prefix('"')?.split('"').next()?.to_string();
                    Some(PathBuf::from(startup::expand(&target)))
                });
                found.push((What::File(path), target));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::How;
    use super::*;
    use std::collections::HashMap;

    /// Made-up places in a folder of their own. Only this is ever written to.
    struct Tree {
        root: PathBuf,
        world: World,
        keys: HashMap<String, Vec<String>>,
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Tree {
        fn new(name: &str) -> Tree {
            let root = std::env::temp_dir().join(format!("tc-find-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            use Place::*;
            let places = [
                (ProgramFiles, "pf"),
                (ProgramData, "pd"),
                (Local, "local"),
                (LocalPrograms, r"local\Programs"),
                (Packages, r"local\Packages"),
                (Roaming, "roaming"),
                (Temp, r"local\Temp"),
                (CrashDumps, r"local\CrashDumps"),
            ];
            let places = places.map(|(p, at)| {
                fs::create_dir_all(root.join(at)).unwrap();
                (p, root.join(at))
            });
            Tree {
                world: World {
                    places: places.into(),
                    names: Vec::new(),
                    ..World::default()
                },
                root,
                keys: HashMap::new(),
            }
        }

        fn dir(&self, at: &str) -> PathBuf {
            let at = self.root.join(at);
            fs::create_dir_all(&at).unwrap();
            at
        }

        fn file(&self, at: &str) -> PathBuf {
            let at = self.root.join(at);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(&at, b"1234").unwrap();
            at
        }

        fn key(&mut self, key: &str, below: &[&str]) {
            let below = below.iter().map(|s| s.to_string()).collect();
            self.keys.insert(key.into(), below);
        }

        fn pc(&self, apps: Vec<App>, starts: Vec<(What, Option<PathBuf>)>) -> Pc {
            let (keys, bare) = (self.keys.clone(), self.keys.clone());
            let full = |hive: &Hive, key: &str| match hive {
                Hive::Machine => key.to_string(),
                Hive::User(sid) => format!(r"{sid}\{key}"),
            };
            Pc {
                sid: Some("S-1".into()),
                apps,
                starts,
                keys: Box::new(move |h, k| {
                    Some(keys.get(&full(h, k)).cloned().unwrap_or_default())
                }),
                bare: Box::new(move |h, k| bare.get(&full(h, k)).is_none_or(Vec::is_empty)),
                signer: |_| None,
                blind: false,
                missed: Vec::new(),
            }
        }

        /// The finds by their place below the root or by their key, and whether each is sure.
        fn finds(&self, traces: &Traces, pc: &Pc) -> Vec<(String, bool)> {
            let (finds, _) = search_with(traces, &self.world, pc, &|_| true);
            let mut all: Vec<(String, bool)> = finds
                .iter()
                .map(|f| {
                    assert_eq!(f.ticked, f.class == Class::Sure);
                    let at = match &f.what {
                        What::Folder(p) | What::File(p) => {
                            p.strip_prefix(&self.root).unwrap().display().to_string()
                        }
                        What::Key(_, k) => k.clone(),
                        What::Value(_, k, n) => format!("{k}:{n}"),
                        What::Service(s) => s.clone(),
                    };
                    (at, f.class == Class::Sure)
                })
                .collect();
            all.sort();
            all
        }
    }

    fn app(name: &str, publisher: &str, folder: Option<PathBuf>) -> App {
        App {
            id: format!("m:{name}"),
            origin: Origin::Machine,
            name: name.into(),
            publisher: publisher.into(),
            version: String::new(),
            size: None,
            date: None,
            last_used: None,
            icon: None,
            folder,
            named: false,
            how: How::Missing,
        }
    }

    /// An app whose icon lies in its folder, which proves the folder.
    fn proven(mut a: App) -> App {
        a.icon = a.folder.as_ref().map(|f| f.join("foobar.exe"));
        a
    }

    fn want(list: &[(&str, bool)]) -> Vec<(String, bool)> {
        let mut all: Vec<_> = list.iter().map(|(a, s)| (a.to_string(), *s)).collect();
        all.sort();
        all
    }

    #[test]
    fn names() {
        assert_eq!(
            products("Acme Foobar 2.1 (x64)", "Acme Ltd"),
            ["acmefoobar", "foobar"]
        );
        assert_eq!(
            products("7-Zip 23.01 (x64 edition)", "Igor"),
            ["7zipx64edition"]
        );
        assert_eq!(products("Foo Bar (64-bit, en-US)", ""), ["foobar"]);
        assert_eq!(products("Foobar (Preview)", ""), ["foobarpreview"]);
        assert_eq!(products("Vim", ""), Vec::<String>::new());
        assert_eq!(makers("The Acme Company, Inc."), ["theacmecompany"]);
        assert_eq!(makers("Acme Software GmbH"), ["acmesoftware", "acme"]);
    }

    /// Two apps of one maker: only what is the one's that goes.
    #[test]
    fn leftovers_of_one_of_two_apps_of_a_maker() {
        let mut t = Tree::new("two");
        let folder = t.dir(r"pf\Foobar");
        let program = t.file(r"pf\Foobar\foobar.exe");
        t.file(r"pf\Foobar\python.exe");
        let other = app("Acme Widget", "Acme Ltd", Some(t.dir(r"pf\Acme\Widget")));
        let gone_app = proven(app("Acme Foobar 2.1 (x64)", "Acme Ltd", Some(folder)));
        let starts = vec![
            (What::Service("foosvc".into()), Some(program.clone())),
            (
                What::Service("other".into()),
                Some(t.dir("x").join("o.exe")),
            ),
        ];
        let traces = note_with(
            &gone_app,
            &t.pc(vec![gone_app.clone(), other.clone()], starts.clone()),
        );
        fs::remove_file(&program).unwrap();

        for at in [
            r"local\Acme\Foobar",
            r"local\Acme\Widget",
            r"local\Acme\Unrelated",
            r"roaming\Foobar",
            r"roaming\Other",
            r"pd\FoobarUpdater",
            r"local\Temp\Foobar",
            r"local\Temp\Foobar-123",
            r"local\Programs\Acme Foobar",
        ] {
            t.dir(at);
        }
        t.file(r"local\CrashDumps\foobar.exe.11.dmp");
        t.file(r"local\CrashDumps\python.exe.11.dmp");
        t.file(r"local\CrashDumps\other.exe.11.dmp");
        t.key("SOFTWARE", &["Acme", "Microsoft", "Other"]);
        t.key(r"SOFTWARE\Acme", &["Foobar", "Widget"]);
        t.key(r"S-1\Software", &["Foobar"]);
        // Its entry stayed although its uninstaller is gone.
        let pc = t.pc(vec![gone_app, other], starts);
        let entry = format!(r"{}\Acme Foobar 2.1 (x64)", super::super::ENTRIES);
        assert_eq!(
            t.finds(&traces, &pc),
            want(&[
                (r"pf\Foobar", true),
                (r"local\Acme\Foobar", true),
                (r"roaming\Foobar", true),
                (r"pd\FoobarUpdater", false),
                (r"local\Temp\Foobar", true),
                (r"local\Programs\Acme Foobar", true),
                (r"local\CrashDumps\foobar.exe.11.dmp", true),
                (r"SOFTWARE\Acme\Foobar", true),
                (r"Software\Foobar", true),
                (&entry, true),
                ("foosvc", true),
            ])
        );
        // A service that is gone already is no find.
        let empty = t.pc(Vec::new(), Vec::new());
        assert!(!t.finds(&traces, &empty).iter().any(|f| f.0 == "foosvc"));
    }

    /// A common word as name: sure only together with the maker.
    #[test]
    fn a_common_word_is_never_enough() {
        let t = Tree::new("word");
        let a = app("Music", "Acme", None);
        t.dir(r"roaming\Music");
        t.dir(r"local\Acme\Music");
        let pc = t.pc(Vec::new(), Vec::new());
        assert_eq!(
            t.finds(&note_with(&a, &pc), &pc),
            want(&[(r"roaming\Music", false), (r"local\Acme\Music", true)])
        );
    }

    /// Another version beside it: only its own folder.
    #[test]
    fn nothing_shared_is_offered() {
        let mut t = Tree::new("shared");
        let folder = t.dir(r"pf\Foobar 2");
        let a = app("Foobar 2.0", "Acme", Some(folder));
        let other = app("Foobar 3.0", "Acme", None);
        t.dir(r"roaming\Foobar");
        t.dir(r"local\Acme\Foobar");
        t.key("SOFTWARE", &["Foobar"]);
        let pc = t.pc(vec![other], Vec::new());
        assert_eq!(
            t.finds(&note_with(&a, &pc), &pc),
            want(&[(r"pf\Foobar 2", false)])
        );
        let (_, notes) = search_with(&note_with(&a, &pc), &t.world, &pc, &|_| true);
        assert_eq!(
            notes.not_searched,
            ["what another installation of Foobar 2.0 uses too"]
        );
    }

    #[test]
    fn a_maker_alone_is_offered_only_empty_and_never_surely() {
        let mut t = Tree::new("maker");
        let a = app("Foobar", "Initech", None);
        t.dir(r"roaming\Initech");
        t.file(r"local\Initech\keep.txt");
        t.key("SOFTWARE", &["Initech"]);
        t.key(r"SOFTWARE\Initech", &["Else"]);
        t.key(r"S-1\Software", &["Initech"]);
        let pc = t.pc(Vec::new(), Vec::new());
        assert_eq!(
            t.finds(&note_with(&a, &pc), &pc),
            want(&[(r"roaming\Initech", false), (r"Software\Initech", false)])
        );
    }

    /// Only claimed by the entry, or outside the usual places: not sure, and nor is what only that
    /// folder's name leads to.
    #[test]
    fn a_folder_that_is_only_claimed() {
        let t = Tree::new("claimed");
        let outside = app("Foobar", "", Some(t.dir(r"elsewhere\Stuffbox")));
        t.dir(r"roaming\Stuffbox");
        let pc = t.pc(Vec::new(), Vec::new());
        assert_eq!(
            t.finds(&note_with(&outside, &pc), &pc),
            want(&[(r"elsewhere\Stuffbox", false), (r"roaming\Stuffbox", false)])
        );
        // Directly in the profile, where people keep their own: also with its program in it.
        let own = proven(app("Projects", "", Some(t.dir("Projects"))));
        t.file(r"Projects\foobar.exe");
        let traces = note_with(&own, &pc);
        assert!(traces.proven);
        assert_eq!(t.finds(&traces, &pc), want(&[("Projects", false)]));
        // A program in a folder of another name proves nothing, unless the entry names that.
        let mut tool = proven(app("Foobar", "Acme", Some(t.dir(r"local\Toolbox"))));
        t.file(r"local\Toolbox\foobar.exe");
        let found = |a: &App| t.finds(&note_with(a, &pc), &pc);
        assert_eq!(found(&tool), want(&[(r"local\Toolbox", false)]));
        tool.named = true;
        assert_eq!(found(&tool), want(&[(r"local\Toolbox", true)]));
        // A portable app inside Documents: proven, and still not sure. The guard refuses it.
        let folder = t.dir(r"Documents\Foobar");
        let inside = proven(app("Foobar", "", Some(folder.clone())));
        let traces = note_with(&inside, &t.pc(Vec::new(), Vec::new()));
        t.file(r"Documents\Foobar\foobar.exe");
        let traces = Traces {
            proven: true,
            ..traces
        };
        assert_eq!(t.finds(&traces, &pc), want(&[(r"Documents\Foobar", false)]));
        let (finds, _) = search_with(&traces, &t.world, &pc, &|w| {
            *w != What::Folder(folder.clone())
        });
        assert!(finds.is_empty());
    }

    /// One library with many games: the library is nobody's.
    #[test]
    fn a_library_of_many_games() {
        let t = Tree::new("library");
        let library = t.dir("library");
        let a = app("Foobar", "", Some(library));
        let other = app("Other Game", "", Some(t.dir(r"library\Other Game")));
        let pc = t.pc(vec![other], Vec::new());
        assert_eq!(t.finds(&note_with(&a, &pc), &pc), want(&[]));
    }

    #[test]
    fn a_store_app_has_only_its_data() {
        let t = Tree::new("store");
        let mut a = app("Foobar", "Acme", None);
        a.origin = Origin::Store;
        a.how = How::Package("Acme.Foobar_1.0.0.0_x64__abc123".into());
        t.dir(r"local\Packages\Acme.Foobar_abc123");
        t.dir(r"local\Packages\Acme.Other_abc123");
        t.dir(r"roaming\Foobar");
        let pc = t.pc(Vec::new(), Vec::new());
        assert_eq!(
            t.finds(&note_with(&a, &pc), &pc),
            want(&[(r"local\Packages\Acme.Foobar_abc123", true)])
        );
        let odd = App {
            how: How::Package(r"..\x_y".into()),
            ..a
        };
        assert_eq!(family(&odd), None);
    }

    #[test]
    fn links_are_not_entered_and_nothing_is_found_blind() {
        let t = Tree::new("link");
        let a = app("Foobar", "Acme", None);
        let there = t.dir(r"elsewhere\Foobar");
        t.file(r"elsewhere\Foobar\f");
        let junction = t.root.join(r"roaming\Foobar");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&junction, &there])
            .output();
        assert!(made.unwrap().status.success());
        t.dir(r"local\Foobar\sub");
        t.file(r"local\Foobar\sub\a");
        let mut pc = t.pc(Vec::new(), Vec::new());
        let (finds, notes) = search_with(&note_with(&a, &pc), &t.world, &pc, &|_| true);
        assert_eq!(
            t.finds(&note_with(&a, &pc), &pc),
            want(&[(r"local\Foobar", true)])
        );
        assert_eq!((finds[0].size, notes.not_searched.len()), (Some(4), 0));
        pc.blind = true;
        assert!(t.finds(&note_with(&a, &pc), &pc).is_empty());
        let _ = fs::remove_dir(&junction);
    }

    /// The finds through the real guard, over made-up places.
    #[test]
    fn what_the_guard_lets_through() {
        let dir = crate::uninstall::remove::tests::Dir::new("find-guard");
        let folder = dir.folder(r"PF\Foobar");
        let a = proven(app("Foobar", "Acme", Some(folder.clone())));
        let mut world = World::test(&dir.0, &a);
        world.add_other("Widget", "Acme", Some(dir.folder(r"Local\Acme\Widget")));
        for at in [
            r"Local\Acme\Foobar",
            r"Roaming\Foobar",
            r"Local\Temp\Foobar",
        ] {
            dir.folder(at);
        }
        dir.file(r"Local\CrashDumps\foobar.exe.1.dmp");
        dir.file(r"PF\Foobar\foobar.exe");
        let t = Tree::new("guard-pc");
        let pc = t.pc(Vec::new(), Vec::new());
        let traces = note_with(&a, &pc);
        let may = |w: &What| world.may_remove(w).is_ok();
        let (finds, _) = search_with(&traces, &world, &pc, &may);
        let sure = finds.iter().filter(|f| f.class == Class::Sure).count();
        assert_eq!((finds.len(), sure), (5, 5), "{finds:?}");

        // A portable app inside Documents is the user's own.
        let folder = dir.folder(r"Documents\Portable");
        let inside = app("Portable", "", Some(folder));
        let world = World::test(&dir.0, &inside);
        let may = |w: &What| world.may_remove(w).is_ok();
        let (finds, _) = search_with(&note_with(&inside, &pc), &world, &pc, &may);
        assert!(finds.is_empty(), "{finds:?}");
    }
}
