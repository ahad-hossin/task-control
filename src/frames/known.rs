//! Which programs are games, by the word of those who know: Windows, the store that has installed
//! it, or the files beside it.
//!
//! Everything is read by the control thread. The sampler and the details only ask for it and look
//! at the answer. What is read here can be written by any program of the user: the worst it can do
//! is to have the frames of the wrong program counted.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{h, HSTRING};
use windows::Data::Json::JsonObject;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::may_be_game;
use crate::apps::{fold, is_file_path, under, AppMeta};
use crate::control::Job;
use crate::open;
use crate::recorder::{lock, Shared};
use crate::reg::{self, Root};
use crate::uninstall::run::Desk;

/// What says that a program is a game, the surest first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    Windows,
    Epic,
    Gog,
    Riot,
    Xbox,
    Steam,
    Engine,
}

impl Why {
    /// It is a game, whatever it does now. The others are only a hint.
    pub fn sure(self) -> bool {
        !matches!(self, Why::Steam | Why::Engine)
    }

    pub fn text(self) -> &'static str {
        match self {
            Why::Windows => t!("Windows knows this as a game."),
            Why::Epic => t!("Installed by Epic Games."),
            Why::Gog => t!("Installed by GOG."),
            Why::Riot => t!("Installed by Riot Games."),
            Why::Xbox => t!("Its files say that it is a game."),
            Why::Steam => t!("Installed by Steam."),
            Why::Engine => t!("Made with a game engine."),
        }
    }
}

/// Where Windows keeps the games it has met, below the hive of the user.
const CHILDREN: &str = r"System\GameConfigStore\Children";
const GOG: &str = r"SOFTWARE\WOW6432Node\GOG.com\Games";
/// Below `ProgramData`.
const EPIC: &str = r"Epic\EpicGamesLauncher\Data\Manifests";
const RIOT: &str = r"Riot Games\Metadata";
/// Any program can add to these lists. More than this is not believed.
const MOST: usize = 4000;
const MOST_BYTES: u64 = 1 << 20;
/// Windows writes the values of a new entry a moment after its key. In 100 ns.
const SETTLED: u64 = 10 * 10_000_000;

/// Folders of Steam with tools: these are no games, unless the user says so.
// lang: no
const TOOLS: [&str; 20] = [
    "aseprite",
    "blender",
    "borderless gaming",
    "displayfusion",
    "fpsvr",
    "gamemaker studio 2",
    "godot engine",
    "krita",
    "lossless scaling",
    "obs studio",
    "ovr_advancedsettings",
    "rpg maker mv",
    "rpg maker mz",
    "sharex",
    "soundpad",
    "steamvr",
    "steamworks shared",
    "virtual desktop",
    "vtube studio",
    "wallpaper_engine",
];

/// Parts of the names of programs that come with a game and are none. In small letters and digits.
const HELPERS: [&str; 22] = [
    "anticheat",
    "battleye",
    "beservice",
    "bugreport",
    "cefprocess",
    "crashclient",
    "crashdump",
    "crashhandler",
    "crashpad",
    "crashreport",
    "crashsender",
    "errorreport",
    "helper",
    "installer",
    "launcher",
    "leagueclient",
    "patcher",
    "redist",
    "setup",
    "startprotectedgame",
    "unins",
    "updater",
];

/// What was read of the lists.
#[derive(Default)]
pub struct Records {
    /// Where the list of Windows is, and when it was last changed and read.
    place: Option<(Root, String)>,
    written: Option<u64>,
    read: u64,
    /// By Windows, as `fold` makes them.
    exes: HashSet<Box<[u16]>>,
    /// Package family names in small letters.
    packages: HashSet<String>,
    /// Of the stores.
    folders: Vec<(String, Why)>,
}

/// Part of `Shared`.
#[derive(Default)]
pub struct State {
    /// By app. `None`: nothing is known of it.
    said: Mutex<HashMap<u32, Option<Why>>>,
    /// Only for the control thread, which holds it while it reads.
    records: Mutex<Records>,
    busy: AtomicBool,
}

/// The answer of the last `ask`. The outer `None`: there was none yet.
pub fn said(s: &Shared, app: u32) -> Option<Option<Why>> {
    lock(&s.known.said).get(&app).copied()
}

#[cfg(test)]
pub(crate) fn answer(s: &Shared, app: u32, why: Option<Why>) {
    lock(&s.known.said).insert(app, why);
}

/// Has the control thread look at the app. `fresh`: at everything, and else only at the list of
/// Windows if that has changed. False when it is still busy with the last question.
pub fn ask(s: &Shared, app: u32, fresh: bool) -> bool {
    let Some(control) = s.control.get() else {
        return false;
    };
    !s.known.busy.swap(true, SeqCst) && control.send(Job::Game(app, fresh)).is_ok()
}

/// The answer to `ask`. May wait for a disk.
pub(crate) fn look(s: &Shared, app: u32, fresh: bool) {
    let meta = lock(&s.apps).meta(app).cloned();
    if let Some(meta) = meta.filter(may_be_game) {
        let mut records = lock(&s.known.records);
        if fresh {
            records.read_all();
        } else {
            records.read_windows();
        }
        let there = |path: &str| fresh && open::look(path).is_ok();
        let why = known(&meta, &records, &there);
        let mut said = lock(&s.known.said);
        let old = said.get(&app).copied().flatten();
        said.insert(app, why.or(old.filter(|_| !fresh)));
    } else {
        lock(&s.known.said).insert(app, None);
    }
    s.known.busy.store(false, SeqCst);
}

/// What is known of a program. `there`: whether there is such a file.
fn known(meta: &AppMeta, records: &Records, there: &dyn Fn(&str) -> bool) -> Option<Why> {
    if !may_be_game(meta) {
        return None;
    }
    if records.exes.contains(&fold(&meta.path))
        || records.packages.contains(&meta.package.to_lowercase())
    {
        return Some(Why::Windows);
    }
    let (dir, file) = meta.path.rsplit_once('\\')?;
    let stem = file.rsplit_once('.').map_or(file, |f| f.0).to_lowercase();
    let plain: String = stem.chars().filter(|c| c.is_alphanumeric()).collect();
    if HELPERS.iter().any(|h| plain.contains(h)) {
        return None;
    }
    let mut stores = records.folders.iter();
    if let Some((_, why)) = stores.find(|(folder, _)| under(&meta.path, folder)) {
        return Some(*why);
    }
    let above = Path::new(dir).ancestors().take(1 + below_game(dir));
    let config = |dir: &Path| there(&dir.join("MicrosoftGame.config").to_string_lossy());
    if above.into_iter().any(config) {
        return Some(Why::Xbox);
    }
    if steam_folder(&meta.path).is_some() {
        return Some(Why::Steam);
    }
    let shipping = stem.ends_with("-shipping");
    (shipping || there(&format!(r"{dir}\UnityPlayer.dll"))).then_some(Why::Engine)
}

/// How many folders `dir` is below that of the whole game. 0 also where that is not known.
fn below_game(dir: &str) -> usize {
    let parts: Vec<_> = dir.split('\\').collect();
    let is = |part: &str| {
        ["common", "WindowsApps", "XboxGames"]
            .iter()
            .any(|n| n.eq_ignore_ascii_case(part))
    };
    let game = parts.iter().position(|p| is(p)).map(|i| i + 1);
    game.map_or(0, |game| (parts.len() - 1).saturating_sub(game))
}

/// The folder of a program that Steam has installed.
fn steam_folder(path: &str) -> Option<&str> {
    let mut parts = path.split('\\');
    while parts.next()?.to_lowercase() != "steamapps" {}
    let common = parts.next()?.eq_ignore_ascii_case("common");
    let folder = parts.next()?;
    (common && parts.next().is_some()).then_some(folder)
}

/// Whether Steam sells it as a tool.
pub(super) fn is_tool(path: &str) -> bool {
    let folder = steam_folder(path).map(str::to_lowercase);
    folder.is_some_and(|f| TOOLS.contains(&&*f))
}

impl Records {
    fn read_all(&mut self) {
        let sid = Desk::read().map(|d| d.sid);
        let place = match sid {
            Ok(sid) => (Root::Users, format!(r"{sid}\{CHILDREN}")),
            Err(_) => (Root::User, CHILDREN.into()),
        };
        self.place = Some(place);
        self.written = None;
        self.read_windows();
        self.folders.clear();
        let data = std::env::var_os("ProgramData").map(PathBuf::from);
        if let Some(data) = data.filter(|d| d.is_absolute()) {
            for text in texts(&data.join(EPIC), &|name| name.ends_with(".item")) {
                self.add(epic(&text), Why::Epic);
            }
            // Each product has a folder of its own.
            for dir in entries(&data.join(RIOT)) {
                for text in texts(&dir, &|name| name.ends_with(".product_settings.yaml")) {
                    self.add(riot(&text), Why::Riot);
                }
            }
        }
        self.read_gog(Root::Machine, GOG);
    }

    fn read_gog(&mut self, root: Root, key: &str) {
        for game in reg::subkeys(root, key)
            .unwrap_or_default()
            .iter()
            .take(MOST)
        {
            let folder = reg::text(root, &format!(r"{key}\{game}"), "path");
            self.add(folder.ok().flatten(), Why::Gog);
        }
    }

    /// Reads the list of Windows if it has changed.
    fn read_windows(&mut self) {
        let Some((root, key)) = self.place.clone() else {
            return;
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_nanos() as u64 / 100 + 116_444_736_000_000_000);
        let written = reg::written(root, &key).ok().flatten();
        let settled = written.is_some_and(|w| w.saturating_add(SETTLED) < self.read);
        if settled && written == self.written {
            return;
        }
        (self.written, self.read) = (written, now);
        self.exes.clear();
        self.packages.clear();
        for game in reg::subkeys(root, &key)
            .unwrap_or_default()
            .iter()
            .take(MOST)
        {
            let key = format!(r"{key}\{game}");
            // A value of another type is an error, and means nothing.
            let text = |name| reg::text(root, &key, name).ok().flatten();
            let kind = reg::number(root, &key, "Type"); // lang: no
            match kind {
                Ok(Some(1)) => {
                    let exe = text("MatchedExeFullPath").filter(|p| is_file_path(p));
                    self.exes.extend(exe.map(|p| fold(&p)));
                }
                Ok(Some(2)) => {
                    let id = text("UtmItemId").unwrap_or_default();
                    let family = id.strip_prefix("P~").and_then(|id| id.split_once('!'));
                    let family = family.map(|f| f.0.to_lowercase());
                    self.packages.extend(family.filter(|f| !f.is_empty()));
                }
                _ => {}
            }
        }
    }

    /// Never a whole drive, nor the client of Riot.
    fn add(&mut self, folder: Option<String>, why: Why) {
        let Some(folder) = folder.map(|f| f.replace('/', r"\")) else {
            return;
        };
        let folder = folder.trim_end_matches('\\');
        let name = folder.rsplit('\\').next().unwrap_or_default();
        let client = name.eq_ignore_ascii_case("Riot Client"); // lang: no
        if is_file_path(folder) && !client {
            self.folders.push((folder.into(), why));
        }
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
    all.map(|e| e.path()).take(MOST).collect()
}

/// The texts in the files of a folder.
fn texts(dir: &Path, wanted: &dyn Fn(&str) -> bool) -> Vec<String> {
    let read = |path: PathBuf| {
        let path = path.to_str().filter(|p| wanted(&p.to_lowercase()))?;
        let (file, _) = open::local(path, FILE_SHARE_READ.0 | 6).ok()?;
        let mut text = Vec::new();
        file.take(MOST_BYTES).read_to_end(&mut text).ok()?;
        String::from_utf8(text).ok()
    };
    entries(dir).into_iter().filter_map(read).collect()
}

/// The folder of a game from a manifest of Epic. `None`: it is something else, such as an engine.
fn epic(text: &str) -> Option<String> {
    let all = JsonObject::Parse(&HSTRING::from(text)).ok()?;
    let kinds = all.GetNamedArray(h!("AppCategories")).ok()?;
    let is_game = |i| kinds.GetStringAt(i).is_ok_and(|k| k == "games");
    let game = (0..kinds.Size().ok()?).any(is_game);
    let folder = all.GetNamedString(h!("InstallLocation")).ok()?;
    game.then(|| folder.to_string_lossy())
}

/// The folder of a product of Riot from its settings, which are YAML.
fn riot(text: &str) -> Option<String> {
    let find = |line: &str| {
        let path = line.strip_prefix("product_install_full_path:")?;
        Some(path.trim().trim_matches(['"', '\'']).to_string())
    };
    text.lines().find_map(find)
}

#[cfg(test)]
mod tests;
