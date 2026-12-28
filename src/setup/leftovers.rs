//! Everything that Task Control leaves on a PC, in one table, and how the data goes. S11.
//!
//! Whatever is not surely ours is named and never deleted.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_ProgramData};

use super::taskmgr::{self, Redirect};
use super::{
    all_done, driver_is_marked, for_5_s, installed, known_folder, plain, programs_dir, task, Done,
    Step, DIR_SDDL, ENTRY, EXE, LINK, NEW, OLD, RESTORE, STATE_KEY, UPDATE,
};
use crate::block;
use crate::lang;
use crate::place;
use crate::reg::{self, Root::Machine};
use crate::sensors::driver;
use crate::single::{self, wide, DATA_DIR};

/// One kind of thing that Task Control, or Windows for it, leaves on the PC.
pub(super) struct Trace {
    /// Only those of `Step::History` are shown: see `data_found`.
    pub name: &'static str,
    /// Which step of the uninstallation takes it away.
    pub step: Step,
    /// The source files that make it. A test knows from this if a new writer is missing here.
    #[cfg_attr(not(test), allow(dead_code))]
    pub writers: &'static [&'static str],
    /// What of it is there now.
    pub look: fn() -> Vec<Found>,
}

pub(super) struct Found {
    /// A path, or a name that the user can look for.
    pub what: String,
    pub bytes: u64,
    /// False: of another user, or perhaps not from us. It is named and left alone.
    pub ours: bool,
}

fn ours(what: impl Into<String>) -> Found {
    let what = what.into();
    Found {
        what,
        bytes: 0,
        ours: true,
    }
}

const HISTORY: &str = n!("History and settings");
pub(crate) const DUMPS: &str = n!("Memory dumps");
pub(crate) const TEMPORARY: &str = n!("Temporary files");

/// The complete list, in the order in which it goes. There is no cache on disk.
pub(super) const TRACES: &[Trace] = &[
    Trace {
        name: "Stand-in for Task Manager", // lang: no
        step: Step::Redirect,
        writers: &["setup/taskmgr.rs"],
        look: || match taskmgr::state() {
            Redirect::On => vec![ours(t!("The replacement of Windows Task Manager"))],
            _ => Vec::new(),
        },
    },
    Trace {
        // Ends with the PC at the latest, so nothing is looked for afterwards.
        name: "Trace session of the network use", // lang: no
        step: Step::Close,
        writers: &["etw.rs"],
        look: Vec::new,
    },
    Trace {
        name: "Disabled apps and blocked networks", // lang: no
        step: Step::Rules,
        writers: &["block.rs"],
        look: || {
            let found = block::found().unwrap_or_default();
            let rules = found.whole.into_iter().chain(found.halves);
            rules
                .map(|(_, path)| ours(tf!("The rule for {path}", path = path)))
                .collect()
        },
    },
    Trace {
        name: DRIVER,
        step: Step::Driver,
        writers: &["sensors/driver.rs"],
        look: || {
            driver_is_marked()
                .then(|| ours(lang::get(DRIVER)))
                .into_iter()
                .collect()
        },
    },
    Trace {
        name: "Scheduled task", // lang: no
        step: Step::Entries,
        writers: &["setup/task.rs"],
        look: || match task::xml() {
            Ok(Some(_)) => vec![ours(tf!("The scheduled task {name}", name = task::NAME))],
            _ => Vec::new(),
        },
    },
    Trace {
        name: "Start menu", // lang: no
        step: Step::Entries,
        writers: &["setup.rs"],
        look: || {
            let link = programs_dir().map(|dir| dir.join(LINK));
            link.map_or(Vec::new(), |l| present(&[&l]))
        },
    },
    Trace {
        name: HISTORY,
        step: Step::History,
        writers: &[
            "db.rs",
            "app.rs",
            "single.rs",
            "measure.rs",
            "frames/probe.rs",
            "place.rs",
            "uninstall/remove.rs",
        ],
        look: || data(HISTORY),
    },
    Trace {
        name: DUMPS,
        step: Step::History,
        writers: &["dump.rs"],
        look: || data(DUMPS),
    },
    Trace {
        name: TEMPORARY,
        step: Step::History,
        writers: &["db.rs", "dump.rs", "sensors/driver.rs"],
        look: || data(TEMPORARY),
    },
    Trace {
        name: n!("Crash reports of Windows"),
        step: Step::History,
        writers: &[],
        look: reports,
    },
    Trace {
        name: "Registry key", // lang: no
        step: Step::Program,
        writers: &[
            "setup.rs",
            "setup/taskmgr.rs",
            "sensors/driver.rs",
            "place.rs",
            "update.rs",
        ],
        // It stays for a driver that waits for a restart, and to know where the data is that was
        // kept: see `remove_program`.
        look: || match reg::exists(Machine, STATE_KEY) {
            Ok(true) if !driver_is_marked() && !place::is_noted() => {
                vec![ours(format!(r"HKEY_LOCAL_MACHINE\{STATE_KEY}"))]
            }
            _ => Vec::new(),
        },
    },
    Trace {
        name: "Program", // lang: no
        step: Step::Program,
        writers: &["setup.rs", "update/load.rs"],
        look: || {
            let mut found = present(&[NEW, OLD, UPDATE, RESTORE]);
            if !installed() {
                found.extend(present(&[EXE])); // otherwise see `delete_after_us`
            }
            found
        },
    },
    Trace {
        name: "Installed apps", // lang: no
        step: Step::Program,
        writers: &["setup.rs"],
        look: || match reg::exists(Machine, ENTRY) {
            Ok(true) => vec![ours(t!("The entry in Installed apps"))],
            _ => Vec::new(),
        },
    },
];

pub(super) const DRIVER: &str = n!("The driver for the CPU temperature");

fn present<P: AsRef<Path>>(paths: &[P]) -> Vec<Found> {
    let there = paths
        .iter()
        .map(AsRef::as_ref)
        .filter(|p| fs::symlink_metadata(p).is_ok());
    there.map(|p| ours(p.display().to_string())).collect()
}

/// Every kind of data that would be deleted, in English, with its size in bytes.
pub(super) fn data_found() -> Vec<(&'static str, u64)> {
    let kinds = TRACES.iter().filter(|t| t.step == Step::History);
    kinds
        .filter_map(|t| {
            let sizes: Vec<_> = (t.look)()
                .into_iter()
                .filter_map(|f| f.ours.then_some(f.bytes))
                .collect();
            (!sizes.is_empty()).then(|| (t.name, sizes.iter().sum()))
        })
        .collect()
}

/// What is still there of everything that the uninstallation should have taken away.
pub(super) fn look_again(everything: bool) -> Vec<Found> {
    let gone = TRACES
        .iter()
        .filter(|t| everything || t.step != Step::History);
    gone.flat_map(|t| (t.look)()).collect()
}

// ----- The data folder -----

pub(crate) struct DataFile {
    pub kind: &'static str,
    pub path: PathBuf,
    pub bytes: u64,
}

fn data(kind: &str) -> Vec<Found> {
    let places = place::all().into_iter();
    let files = places.flat_map(|dir| data_files(&dir).unwrap_or_default());
    let files = files.filter(|f| f.kind == kind);
    files
        .map(|f| Found {
            what: f.path.display().to_string(),
            bytes: f.bytes,
            ours: true,
        })
        .collect()
}

/// The folders that we make in the data folder.
const DUMP_DIR: &str = "dumps";
const DRIVER_DIR: &str = "driver";
/// Registry entries of apps that were uninstalled: see `uninstall::remove`.
pub(crate) const REMOVED_DIR: &str = "removed";

/// The kind of a file with this name, if the name is one of ours.
type KindOf = fn(&str) -> Option<&'static str>;

/// Our files in the data folder, by their names. Goes through no link.
pub(crate) fn data_files(dir: &Path) -> Done<Vec<DataFile>> {
    let mut files = Vec::new();
    let places: [(PathBuf, KindOf); 4] = [
        (dir.into(), kind_of_history),
        (dir.join(DUMP_DIR), kind_of_dump),
        (dir.join(DRIVER_DIR), |name| {
            let known = driver::FILES.iter().any(|(f, _)| *f == name);
            known.then_some(TEMPORARY)
        }),
        (dir.join(REMOVED_DIR), |name| {
            crate::uninstall::remove::is_backup(name).then_some(HISTORY)
        }),
    ];
    for (place, kind) in places {
        // A link is no folder here.
        if !fs::symlink_metadata(&place).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let failed = |e| {
            format!(
                "{} {e}",
                tf!("{file} could not be read.", file = place.display())
            )
        };
        for entry in fs::read_dir(&place).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let meta = entry.metadata().map_err(failed)?; // of a link itself
            let kind = entry.file_name().to_str().and_then(kind);
            if let (Some(kind), true) = (kind, meta.is_file()) {
                files.push(DataFile {
                    kind,
                    path: entry.path(),
                    bytes: meta.len(),
                });
            }
        }
    }
    Ok(files)
}

/// Why this is not surely a data folder of ours, as the end of a sentence. `None`: it is one.
pub(crate) fn not_ours(dir: &Path, needs_history: bool) -> Option<String> {
    let look = || -> Done<Option<String>> {
        let known = data_files(dir)?;
        let subs = [DUMP_DIR, DRIVER_DIR, REMOVED_DIR].map(|d| dir.join(d));
        for folder in subs.iter().map(PathBuf::as_path).chain([dir]) {
            if !fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
                continue; // if it is there, it is found below as something else
            }
            for entry in fs::read_dir(folder).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                let sub = subs.contains(&path) && entry.file_type().is_ok_and(|t| t.is_dir());
                if !sub && !known.iter().any(|f| f.path == path) {
                    return Ok(Some(tf!(
                        "{file} is not from Task Control",
                        file = path.display()
                    )));
                }
            }
        }
        let history = known.iter().any(|f| f.path == dir.join("history.db"));
        Ok((needs_history && !history).then(|| t!("there is no history in it").into()))
    };
    look().unwrap_or_else(|e| Some(tf!("it could not be read ({why})", why = e)))
}

/// The names that `db`, `app`, `single`, `measure` and `frames::probe` give.
fn kind_of_history(name: &str) -> Option<&'static str> {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    let sides = ["-wal", "-shm", "-journal"];
    let main = sides.iter().find_map(|s| name.strip_suffix(s));
    let main = main.unwrap_or(name);
    if [
        "history.db",
        "crash.log",
        "measure.log",
        "frames.log",
        "lock",
    ]
    .contains(&main)
    {
        return Some(HISTORY);
    }
    if let Some(rest) = main.strip_prefix("history.damaged-") {
        return rest
            .strip_suffix(".db")
            .is_some_and(number)
            .then_some(HISTORY);
    }
    let (version, end) = main.strip_prefix("history.v")?.split_once('.')?;
    match end {
        _ if !number(version) => None,
        "bak" => Some(HISTORY),
        "tmp" => Some(TEMPORARY),
        _ => None,
    }
}

/// `<name>-<process ID>-<date>-<time>.dmp`, with `.part` while it is written.
fn kind_of_dump(name: &str) -> Option<&'static str> {
    let part = name.strip_suffix(".part");
    let main = part.unwrap_or(name).strip_suffix(".dmp")?;
    let parts: Vec<_> = main.rsplitn(4, '-').collect();
    let [time, date, pid, app] = parts[..] else {
        return None;
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let ours = time.len() == 6
        && date.len() == 8
        && !app.is_empty()
        && [time, date, pid].into_iter().all(number);
    ours.then_some(if part.is_some() { TEMPORARY } else { DUMPS })
}

/// Deletes our files in the data folder, then the folder if it is empty. What is in use goes at the
/// next restart and is added to `waiting`. Returns a note if the folder stays because of others.
pub(super) fn delete_data(dir: &Path, waiting: &mut Vec<String>) -> Done<Option<String>> {
    if matches!(fs::symlink_metadata(dir), Err(e) if e.kind() == ErrorKind::NotFound) {
        return Ok((!place::drive_there(dir)).then(|| {
            tf!(
                "The history in {folder} was not deleted, because its drive is missing. Delete that folder yourself.",
                folder = dir.display()
            )
        }));
    }
    // Held open, so that the names below mean files in our folder, where only administrators write.
    // That is also why Windows may be told to delete them later.
    let folder = single::private_folder(dir).map_err(|why| {
        tf!(
            "The history was not deleted. The folder {folder} is a link or has other rights ({why}). Look into it and delete what you do not need.",
            folder = dir.display(),
            why = format!("{why:?}")
        )
    })?;
    let dir = &single::firm_path(*folder).ok_or(t!("Windows did not say where the history is."))?;
    let mut later = |path: &Path| {
        let done = at_restart(path);
        if done.is_ok() {
            waiting.push(path.display().to_string());
        }
        done
    };
    let left = delete_files(dir, &mut later);
    drop(folder);
    let stays = !remove_folder(dir, waiting, &at_restart);
    all_done(left.into_iter())?;
    Ok(stays.then(|| {
        tf!(
            "The folder {folder} stays, because other files are in it.",
            folder = dir.display()
        )
    }))
}

/// Deletes our files in a data folder that is not used any more, and the folder if it is empty.
/// What is in use is an error and never left to the next restart: the data can come back here.
pub(crate) fn delete_left(dir: &Path) -> Done {
    if matches!(fs::symlink_metadata(dir), Err(e) if e.kind() == ErrorKind::NotFound) {
        return Ok(());
    }
    let folder = single::ours(dir).map_err(|why| {
        tf!(
            "The old data in {folder} was not deleted: the folder is a link or has other rights ({why}).",
            folder = dir.display(),
            why = format!("{why:?}")
        )
    })?;
    let dir =
        &single::firm_path(*folder).ok_or(t!("Windows did not say where the old data is."))?;
    let left = delete_files(dir, &mut |_| Err(t!("It is in use.").into()));
    drop(folder);
    remove_folder(dir, &mut Vec::new(), &|_| Err(String::new()));
    all_done(left.into_iter())
}

/// Goes on after a failure and returns what is left.
fn delete_files(dir: &Path, later: &mut dyn FnMut(&Path) -> Done) -> Vec<String> {
    let files = match data_files(dir) {
        Ok(files) => files,
        Err(e) => return vec![e],
    };
    let mut left = Vec::new();
    for file in files {
        let mut in_use = false;
        let done = for_5_s(|| match fs::remove_file(&file.path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                in_use = e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32);
                Err(format!(
                    "{} {e}",
                    tf!("{file} could not be deleted.", file = file.path.display())
                ))
            }
            _ => Ok(()),
        });
        left.extend(match done {
            Err(e) if in_use => later(&file.path).err().map(|why| format!("{e} {why}")),
            done => done.err(),
        });
    }
    left
}

/// Removes the folder and ours in it if nothing is in them, or at the restart if only things of
/// `waiting` are. False: something else is in it.
fn remove_folder(dir: &Path, waiting: &mut Vec<String>, later: &dyn Fn(&Path) -> Done) -> bool {
    let subs = [DUMP_DIR, DRIVER_DIR, REMOVED_DIR].map(|d| dir.join(d));
    for folder in subs.iter().map(PathBuf::as_path).chain([dir]) {
        let there = fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir());
        if !there || fs::remove_dir(folder).is_ok() {
            continue;
        }
        let all_wait = fs::read_dir(folder).is_ok_and(|mut entries| {
            entries.all(|e| e.is_ok_and(|e| waiting.contains(&e.path().display().to_string())))
        });
        // The order counts: a folder is asked for after what is in it.
        if all_wait && later(folder).is_ok() {
            waiting.push(folder.display().to_string());
        }
    }
    fs::symlink_metadata(dir).is_err() || waiting.contains(&dir.display().to_string())
}

/// Only for paths where no normal program can put something else in the meantime.
fn at_restart(path: &Path) -> Done {
    let path = wide(path);
    // SAFETY: the name ends with NUL. No new name: delete.
    unsafe {
        MoveFileExW(
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    }
    .map_err(plain)
}

/// Whether Windows will delete something of the data folder at the next restart. New data there
/// would go with it.
pub(super) fn data_waits() -> Done<bool> {
    waits(Path::new(DATA_DIR))
}

/// The same for a folder that data is to go to.
pub(crate) fn waits(dir: &Path) -> Done<bool> {
    let key = r"SYSTEM\CurrentControlSet\Control\Session Manager";
    let list = reg::texts(Machine, key, "PendingFileRenameOperations").map_err(plain)?;
    Ok(waits_in(&list, &dir.to_string_lossy()))
}

/// Windows writes `\??\C:\folder\file`, followed by the new name or an empty line.
fn waits_in(list: &[String], dir: &str) -> bool {
    let dir = dir.to_lowercase();
    list.iter().any(|path| {
        let path = path.trim_start_matches(['*', '1', '2', '!']).to_lowercase();
        let rest = path
            .strip_prefix(r"\??\")
            .and_then(|p| p.strip_prefix(&dir));
        rest.is_some_and(|r| r.is_empty() || r.starts_with('\\'))
    })
}

// ----- What Windows writes when we crash -----

const REPORTS: [&str; 2] = [
    r"Microsoft\Windows\WER\ReportArchive",
    r"Microsoft\Windows\WER\ReportQueue",
];
const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";

/// For the whole PC, for this user and for the others, whose reports are only named.
fn reports() -> Vec<Found> {
    let mut found = Vec::new();
    for (base, mine) in bases() {
        found.extend(reports_in(&base).into_iter().map(|dir| Found {
            bytes: size_of_files(&dir),
            what: dir.display().to_string(),
            ours: mine,
        }));
        // Only if the user has switched them on. They do not say which program of this name it was.
        let dumps = fs::read_dir(base.join("CrashDumps"));
        found.extend(dumps.into_iter().flatten().flatten().filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let named = name.starts_with("taskcontrol.exe") && name.ends_with(".dmp");
            named.then(|| Found {
                what: e.path().display().to_string(),
                bytes: 0,
                ours: false,
            })
        }));
    }
    found
}

/// Where the folders of `REPORTS` are. True: for the whole PC or for this user.
fn bases() -> Vec<(PathBuf, bool)> {
    let folder = |id: &GUID| known_folder(id).ok();
    let own = folder(&FOLDERID_LocalAppData);
    let mut all = Vec::new();
    all.extend(folder(&FOLDERID_ProgramData).map(|p| (p, true)));
    for user in reg::subkeys(Machine, PROFILES).unwrap_or_default() {
        let path = reg::text(Machine, &format!(r"{PROFILES}\{user}"), "ProfileImagePath");
        let Ok(Some(path)) = path else { continue };
        let path = Path::new(&path).join(r"AppData\Local");
        // Those of Windows itself are written with `%SystemRoot%`. We never run as one of them.
        let system = path.to_string_lossy().starts_with('%');
        let is_own = own
            .as_ref()
            .is_some_and(|o| o.as_os_str().eq_ignore_ascii_case(&path));
        if !system && !is_own {
            all.push((path, false));
        }
    }
    all.extend(own.map(|p| (p, true)));
    all
}

/// The reports about our program below `base`.
fn reports_in(base: &Path) -> Vec<PathBuf> {
    let folders = REPORTS.iter().flat_map(|r| fs::read_dir(base.join(r)));
    folders
        .flatten()
        .flatten()
        .filter(|e| {
            // Such as `AppCrash_taskcontrol.exe_<numbers>`, or `AppHang_`.
            let name = e.file_name().to_string_lossy().to_lowercase();
            let of_us = name.split_once('_').map(|(_, n)| n);
            of_us.is_some_and(|n| n.starts_with("taskcontrol."))
                && e.file_type().is_ok_and(|t| t.is_dir())
                && is_about_us(&e.path())
        })
        .map(|e| e.path())
        .collect()
}

/// The report names the installed program or this very file. Other programs have the same name.
fn is_about_us(report: &Path) -> bool {
    let mut bytes = Vec::new();
    let file = File::open(report.join("Report.wer"));
    if file
        .and_then(|f| f.take(1 << 20).read_to_end(&mut bytes))
        .is_err()
    {
        return false;
    }
    let units = bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b));
    let text = String::from_utf16_lossy(&units.collect::<Vec<_>>());
    let app = text.lines().find_map(|l| l.strip_prefix("AppPath="));
    let own = std::env::current_exe().unwrap_or_default();
    app.is_some_and(|app| {
        [EXE, NEW].iter().any(|e| e.eq_ignore_ascii_case(app))
            || own.as_os_str().eq_ignore_ascii_case(app)
    })
}

fn size_of_files(dir: &Path) -> u64 {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .sum()
}

pub(super) fn delete_reports() -> Done {
    let mine = bases().into_iter().filter(|b| b.1);
    let reports = mine.flat_map(|(base, _)| reports_in(&base));
    all_done(reports.filter_map(|r| delete_report(&r).err()))
}

/// Normal programs may write around here. So the folder is held open and not a link, and the files
/// are reached by where it really is: nobody can lead us from there to another place.
fn delete_report(dir: &Path) -> Done {
    let failed = |why: String| {
        format!(
            "{} {why}",
            tf!("{file} could not be deleted.", file = dir.display())
        )
    };
    let (held, _) =
        single::open_folder(dir, DIR_SDDL).map_err(|why| failed(format!("({why:?})")))?;
    let real = single::real_path(*held).ok_or_else(|| failed(String::new()))?;
    if !is_about_us(&real) {
        return Err(failed(t!("It was changed just now.").into()));
    }
    let files = fs::read_dir(&real).map_err(|e| failed(e.to_string()))?;
    // The report itself last: by it the folder is known to be ours the next time.
    let (report, other): (Vec<_>, Vec<_>) = files
        .flatten()
        .map(|f| f.path())
        .partition(|p| p.ends_with("Report.wer"));
    for file in other.iter().chain(&report) {
        fs::remove_file(file).map_err(|e| failed(e.to_string()))?;
    }
    drop(held);
    fs::remove_dir(&real).map_err(|e| failed(e.to_string()))
}

#[cfg(test)]
mod tests;
