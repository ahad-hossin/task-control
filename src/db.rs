//! SQLite storage, recovery, rollup, pruning and range queries. T3.
//!
//! The history cannot be recorded again, so the rules here are about never losing it:
//! - `m1_done` and `m5_done` say "every row of the finer level below this time has been rolled up since it was
//!   last written". Writing a row below a mark lowers the mark in the same transaction, and deleting never
//!   passes a mark that is committed.
//! - A rollup row is never replaced by one that covers less recording.
//! - A damaged file is renamed and kept. It is never deleted, overwritten or written to.
//! - A file of an older version is copied to `history.v<N>.bak` before it is changed, and changed in one
//!   transaction: whenever the program ends, the file is of the old version or of the new one.
//! - An installation that failed puts that copy back, see `go_back`, and sets the newer file aside.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{ffi, Connection, ErrorCode, OpenFlags, OptionalExtension, Result};
use windows::core::HSTRING;
use windows::Win32::Foundation::{ERROR_CRC, ERROR_DEVICE_HARDWARE_ERROR, ERROR_FILE_CORRUPT};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

use crate::control::Rule;
use crate::facts::{Facts, Sign};
use crate::model::{
    Entry, Level, Measure, Row, SysVals, D_DISK_PK, D_DISK_R, D_DISK_W, D_GPU, D_GPU_PK, D_TEMP,
    D_TEMP_PK, NS, SYS_COLS,
};
use crate::pack;
use crate::rollup::{dev_peak, reconstruct, roll_use, rollup};
use crate::totals;
use crate::ui::graph::Pt;

const FILE: &str = "history.db";
const APP_ID: i64 = 0x5443_4C31;
pub(crate) const VERSION: i64 = 6;
/// Tables and indexes that version 1 made and each later one added. A file of ours must have those of its version.
const OBJECTS: [&[&str]; VERSION as usize] = [
    &[
        "meta", "app", "device", "s1", "m1", "m5", "m1_sys", "m5_sys",
    ],
    &[
        "activity",
        "rule",
        "event",
        "event_t",
        "event_key",
        "event_unread",
        "baseline",
        "disk_health",
        "space",
    ],
    &["s1_dev", "m1_dev", "m5_dev"],
    &["ai_client", "ai_log", "flag", "flag_state", "flag_key"],
    &["alert", "alert_key"],
    &["app_day", "held"],
];
/// System columns of version 1, and those that version 2 added. `SYS_COLS` is what there is now.
const COLS_1: [&str; 23] = [
    "cpu",
    "cpu_pk",
    "mem",
    "mem_pk",
    "mem_total",
    "commit_kb",
    "disk_r",
    "disk_w",
    "disk_pk",
    "disk_act",
    "disk_act_pk",
    "gpu",
    "gpu_pk",
    "vram",
    "vram_pk",
    "vram_total",
    "net_rx",
    "net_tx",
    "net_pk",
    "procs",
    "procs_pk",
    "threads",
    "handles",
];
const COLS_2: [&str; 7] = [
    "cpu_temp",
    "cpu_temp_pk",
    "e_cpu",
    "e_gpu",
    "e_est",
    "e_loss",
    "power_pk",
];
/// Seconds the copy from before an upgrade is kept.
const KEEP_BACKUP: u64 = 30 * 86_400;
/// Page size of a new file. Measured by `bench_page_size` on rolled-up rows of about 2 KB: with 4 KB pages a
/// year takes 237 to 453 MB depending on whether two rows still fit a page, with 8 KB 237 to 309 MB, with
/// 16 KB 237 to 268 MB; an hour of recording writes 8, 11 and 16 MB. 8 KB avoids the cliff of 4 KB without
/// the extra writing of 16 KB.
const PAGE_SIZE: u32 = 8192;
/// The log is copied into the main file after about this many bytes.
const CHECKPOINT_BYTES: u32 = 1 << 20;
/// Seconds a level is kept: S1 for 3 days, M1 for 30 days.
const KEEP_S1: i64 = 259_200;
const KEEP_M1: i64 = 2_592_000;
/// The setting that says how long history is kept: "30d", "6m", or empty for all of it.
pub const KEEP: &str = "keep_history";
/// What it is for somebody new.
pub const KEEP_NEW: &str = "1m";
/// Most buckets rolled per level in one call, so catching up after a long stop cannot stall the writer thread.
const ROLL_MAX: usize = 120;
/// Most of a level deleted in one call, counted in seconds from its oldest row: 6 hours of S1, 5 days of M1,
/// and a day of M5 when the user has old history deleted.
/// A clock that is wrong for a few minutes can therefore cost only the oldest part of a level, not all of it.
const PRUNE_S1: i64 = 21_600;
const PRUNE_M1: i64 = 432_000;
const PRUNE_M5: i64 = 86_400;
/// Most points or sampled rows one query returns.
const MAX_BUCKETS: i128 = 4096;
/// The longest S1 range `pick_level` asks for.
const MAX_S1_ROWS: i64 = 10_800;
const GIB: u64 = 1 << 30;
/// `meta` keys that are not settings.
pub(crate) const RESERVED: [&str; 7] = [
    "clean",
    "m1_done",
    "m5_done",
    "days_done",
    "recovered_from",
    "events_from",
    MOVED_TO,
];
/// The folder for which this file was copied and checked, see `place`. A new file never has it.
pub(crate) const MOVED_TO: &str = "moved_to";

pub struct Db {
    conn: Connection,
    path: PathBuf,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OpenOutcome {
    Opened,
    Created,
    Recovered { kept: PathBuf },
    TooNew(u32),
}

enum Checked {
    /// The database and whether it was created now.
    Ready(Db, bool),
    TooNew(u32),
    Damaged,
}

/// Opens `history.db` in `dir`. The database is `None` only for `TooNew`.
///
/// A damaged file is renamed to `history.damaged-YYYYMMDD-HHMMSS.db` and a new one is started. An error means
/// nothing was changed and the caller must run without storage: this covers a file locked by another program,
/// and a damaged file that could not be renamed.
pub fn open(dir: &Path) -> Result<(Option<Db>, OpenOutcome)> {
    open_paged(dir, PAGE_SIZE)
}

/// `open` with the page size a new file gets.
fn open_paged(dir: &Path, page: u32) -> Result<(Option<Db>, OpenOutcome)> {
    fs::create_dir_all(dir).map_err(io_err)?;
    let path = dir.join(FILE);
    let checked = match open_file(&path, page) {
        Err(e) if Db::is_corruption(&e) => Checked::Damaged,
        other => other?,
    };
    match checked {
        Checked::Ready(db, true) => Ok((Some(db), OpenOutcome::Created)),
        Checked::Ready(db, false) => Ok((Some(db), OpenOutcome::Opened)),
        Checked::TooNew(v) => Ok((None, OpenOutcome::TooNew(v))),
        Checked::Damaged => {
            let (db, kept) = start_over(&path, page)?;
            Ok((Some(db), OpenOutcome::Recovered { kept }))
        }
    }
}

/// Sets the damaged file at `path` aside and starts a new one there. Returns it with the kept file's path.
/// No connection to the file may be open. On an error the damaged file is where it was, untouched.
fn start_over(path: &Path, page: u32) -> Result<(Db, PathBuf)> {
    let kept = set_aside(path, &stamp(unix_now()))?;
    let Checked::Ready(db, _) = open_file(path, page)? else {
        return Err(io_err(t!("the new history file is not usable")));
    };
    set_meta(&db.conn, "recovered_from", kept.to_string_lossy())?;
    Ok((db, kept))
}

/// Opens and checks one file. The connection is closed again unless the result is `Ready`.
fn open_file(path: &Path, page: u32) -> Result<Checked> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    // Closing must not copy the log into the main file: that would write to a file that may be damaged, or
    // that a newer version owns. `close_clean` does it on purpose instead.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    // Nothing is written until the file is known to be ours and of a version we know.
    let app_id: i64 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let expected = OBJECTS[..version.clamp(0, VERSION) as usize].concat();
    let (objects, ours): (i64, Option<i64>) = conn.query_row(
        &format!(
            "SELECT count(*), sum(name IN ('{}')) FROM sqlite_master",
            expected.join("','")
        ),
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let created = app_id == 0 && version == 0 && objects == 0;
    let mut clean = false;
    if !created {
        if app_id != APP_ID {
            return Ok(Checked::Damaged);
        }
        if version > VERSION {
            return Ok(Checked::TooNew(u32::try_from(version).unwrap_or(u32::MAX)));
        }
        if version < 1 || ours != Some(expected.len() as i64) {
            return Ok(Checked::Damaged);
        }
        // The whole file is read only after an unclean stop (plan Q17).
        clean = meta_int(&conn, "clean")? == Some(1);
        if !clean {
            let check = || conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0));
            // It also calls a page damaged that could only not be read just now. So all of the file has to
            // be readable, and to be found damaged twice.
            if check()? != "ok" {
                let lost = match read_all(path) {
                    Err(e) if is_lost(&e) => true,
                    read => read.map(|()| false).map_err(io_err)?,
                };
                if lost || check()? != "ok" {
                    return Ok(Checked::Damaged);
                }
            }
        }
    }
    if created {
        // Only an empty file takes a page size, and only before it switches to the log.
        conn.execute_batch(&format!("PRAGMA page_size={page}"))?;
    }
    // Without `temp_store`, what SQLite sorts would go to the user's temp folder, which every program can read.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-512;
         PRAGMA temp_store=MEMORY;",
    )?;
    // The checkpoint limit counts pages, so it follows the page size the file really has.
    let page: u32 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    conn.execute_batch(&format!(
        "PRAGMA wal_autocheckpoint={}",
        CHECKPOINT_BYTES / page.max(512)
    ))?;
    if !created && version < VERSION {
        backup(&conn, path, version)?;
    }
    migrate(&conn, version)?;
    if clean && version == VERSION {
        drop_old_backups(path);
    }
    set_meta(&conn, "clean", 0)?;
    let path = path.to_path_buf();
    Ok(Checked::Ready(Db { conn, path }, created))
}

/// An error if a part of the file or of its log cannot be read.
fn read_all(path: &Path) -> std::io::Result<()> {
    for file in [path.to_path_buf(), with(path, "-wal")] {
        match fs::File::open(file) {
            Ok(mut file) => drop(std::io::copy(&mut file, &mut std::io::sink())?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The disk has lost this part. Waiting does not help, as it does when another program holds the file.
fn is_lost(e: &std::io::Error) -> bool {
    [ERROR_CRC, ERROR_DEVICE_HARDWARE_ERROR, ERROR_FILE_CORRUPT]
        .iter()
        .any(|lost| e.raw_os_error() == Some(lost.0 as i32))
}

/// Path of the copy of a version `version` file, finished (`bak`) or being written (`tmp`).
fn backup_path(path: &Path, version: i64, ext: &str) -> PathBuf {
    path.with_file_name(format!("history.v{version}.{ext}"))
}

fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Copies the file, with what is still in its log, to `history.v<N>.bak`. That name only ever holds a
/// complete copy. The file itself is not changed, whatever goes wrong.
fn backup(conn: &Connection, path: &Path, version: i64) -> Result<()> {
    let (tmp, bak) = (
        backup_path(path, version, "tmp"),
        backup_path(path, version, "bak"),
    );
    remove_if_there(&tmp).map_err(io_err)?;
    let need = file_size(path) + GIB;
    if path
        .parent()
        .and_then(free_bytes)
        .is_some_and(|free| free < need)
    {
        let why = t!("not enough disk space to copy the history before changing it").to_owned();
        let full = ffi::Error::new(ffi::SQLITE_FULL);
        return Err(rusqlite::Error::SqliteFailure(full, Some(why)));
    }
    let copy = || {
        let name = tmp
            .to_str()
            .ok_or_else(|| io_err(t!("unusable folder name")))?;
        conn.execute("VACUUM INTO ?1", [name])?; // lang: no
        let written = fs::OpenOptions::new().write(true).open(&tmp);
        written.and_then(|f| f.sync_all()).map_err(io_err)?;
        fs::rename(&tmp, &bak).map_err(io_err)
    };
    copy().inspect_err(|_| {
        let _ = remove_if_there(&tmp);
    })
}

/// Deletes the copies from before an upgrade: old ones, and those that were never finished.
fn drop_old_backups(path: &Path) {
    for version in 1..VERSION {
        let _ = remove_if_there(&backup_path(path, version, "tmp"));
        let bak = backup_path(path, version, "bak");
        let made = fs::metadata(&bak).and_then(|m| m.modified());
        // A time in the future gives an error here, and the copy stays.
        let age = made.ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a.as_secs() > KEEP_BACKUP) {
            let _ = fs::remove_file(bak);
        }
    }
}

/// Brings the schema from version `from` to `VERSION`, all in one transaction. Version 0 is a new, empty file.
/// It goes through every version, so a new file and an upgraded one are the same.
fn migrate(conn: &Connection, from: i64) -> Result<()> {
    if from >= VERSION {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    if from < 1 {
        tx.execute_batch(&version_1())?;
    }
    if from < 2 {
        tx.execute_batch(&version_2())?;
        // Apps first seen before this are not news: neither those of an old file nor those that run when a
        // new one is made.
        set_meta(&tx, "events_from", unix_now() as i64 + 60)?;
    }
    if from < 3 {
        // `Row::by_dev`. No row is "unknown". Tables of their own, as a column would make a look at a
        // long time read all app lists.
        tx.execute_batch(
            "CREATE TABLE s1_dev(t INTEGER PRIMARY KEY, apps BLOB NOT NULL);
             CREATE TABLE m1_dev(t INTEGER PRIMARY KEY, apps BLOB NOT NULL);
             CREATE TABLE m5_dev(t INTEGER PRIMARY KEY, apps BLOB NOT NULL);",
        )?;
    }
    if from < 4 {
        // See `ai`. A client ID is never used again: its flags stay when it is removed.
        // flag.kind and about are `ai::About`; state, level, suggest and verb are `ai` enums.
        tx.execute_batch(
            "CREATE TABLE ai_client(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL,
                 key BLOB NOT NULL UNIQUE, state INTEGER NOT NULL, path TEXT, signer TEXT, sha256 BLOB,
                 made INTEGER NOT NULL, last INTEGER);
             CREATE TABLE ai_log(id INTEGER PRIMARY KEY, t INTEGER NOT NULL, client INTEGER NOT NULL,
                 ask INTEGER NOT NULL, about TEXT NOT NULL, bytes INTEGER NOT NULL, status INTEGER NOT NULL);
             CREATE TABLE flag(id INTEGER PRIMARY KEY, client INTEGER NOT NULL, made INTEGER NOT NULL,
                 kind INTEGER NOT NULL, key TEXT NOT NULL, about TEXT NOT NULL, app INTEGER,
                 subject TEXT NOT NULL, path TEXT, sha256 BLOB, level INTEGER NOT NULL, reason TEXT NOT NULL,
                 evidence TEXT NOT NULL, suggest INTEGER NOT NULL, state INTEGER NOT NULL, decided INTEGER,
                 verb INTEGER);
             CREATE INDEX flag_state ON flag(state);
             CREATE INDEX flag_key ON flag(kind,key);",
        )?;
    }
    if from < 5 {
        // See `alerts`. cause, level, state and done are enums there and in `ai`. key: what makes two the
        // same, as the path. facts: lines 'Name: text'. first, last, decided: Unix seconds.
        tx.execute_batch(
            "CREATE TABLE alert(id INTEGER PRIMARY KEY, cause INTEGER NOT NULL, key TEXT NOT NULL,
                 level INTEGER NOT NULL, app INTEGER, event INTEGER, name TEXT NOT NULL, path TEXT,
                 sha256 BLOB, first INTEGER NOT NULL, last INTEGER NOT NULL, count INTEGER NOT NULL,
                 live INTEGER NOT NULL, value INTEGER, usual INTEGER, facts TEXT NOT NULL,
                 state INTEGER NOT NULL, decided INTEGER, done INTEGER);
             CREATE INDEX alert_key ON alert(cause,key);",
        )?;
    }
    if from < 6 {
        // app_day is derived from m5 and can be made again: see `totals`. day: Unix seconds / 86400.
        // cpu: 0.01% times seconds. energy: 0.1 J. held: what an automatic rule has changed and not
        // yet undone, one row per process, written before the change.
        tx.execute_batch(
            "CREATE TABLE app_day(app INTEGER NOT NULL, day INTEGER NOT NULL, secs INTEGER NOT NULL,
                 cpu INTEGER NOT NULL, rx INTEGER NOT NULL, tx INTEGER NOT NULL, rd INTEGER NOT NULL,
                 wr INTEGER NOT NULL, energy INTEGER NOT NULL, PRIMARY KEY(app,day)) WITHOUT ROWID;
             CREATE TABLE held(pid INTEGER NOT NULL, start INTEGER NOT NULL, app INTEGER NOT NULL,
                 prio INTEGER NOT NULL, slow INTEGER NOT NULL, PRIMARY KEY(pid,start)) WITHOUT ROWID;",
        )?;
    }
    tx.execute_batch(&format!("PRAGMA user_version={VERSION}"))?;
    tx.commit()
}

/// Everything a graph reads, without the app lists: a year of 5-minute rows is a few MB here and
/// hundreds of MB in the table. S1 is only ever read a few hours at a time and has none.
fn sys_index(table: &str, cols: &[&str]) -> String {
    format!(
        "CREATE INDEX {table}_sys ON {table}(t,n,{},dev);",
        cols.join(",")
    )
}

/// From an empty file to version 1. Files with it are out there, so this never changes.
fn version_1() -> String {
    let level = |t: &str| {
        format!(
            "CREATE TABLE {t}(t INTEGER PRIMARY KEY, n INTEGER NOT NULL, {} INTEGER,
             dev BLOB NOT NULL, apps BLOB NOT NULL);",
            COLS_1.join(" INTEGER, ") // lang: no
        )
    };
    format!(
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value) WITHOUT ROWID;
         CREATE TABLE app(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE COLLATE NOCASE, name TEXT,
                          publisher TEXT, file_size INTEGER, file_mtime INTEGER, first_seen INTEGER NOT NULL);
         CREATE TABLE device(id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, key TEXT NOT NULL, name TEXT,
                             UNIQUE(kind,key));
         {} {} {} {} {}
         PRAGMA application_id={APP_ID};",
        level("s1"),
        level("m1"),
        level("m5"),
        sys_index("m1", &COLS_1),
        sys_index("m5", &COLS_1)
    )
}

/// From version 1 to 2. A column that is new in an old row is NULL, which is "unknown".
fn version_2() -> String {
    let mut sql = String::from(
        "ALTER TABLE app ADD COLUMN sign INTEGER;       -- facts::Sign; NULL = not checked yet
         ALTER TABLE app ADD COLUMN signer TEXT;        -- name in the certificate, only when sign = 1
         ALTER TABLE app ADD COLUMN country TEXT;
         ALTER TABLE app ADD COLUMN package TEXT;       -- Store package family name
         ALTER TABLE app ADD COLUMN sha256 BLOB;
         ALTER TABLE app ADD COLUMN version TEXT;
         ALTER TABLE app ADD COLUMN last_seen INTEGER;  -- when the first process started or the last one ended
         CREATE TABLE activity(app INTEGER NOT NULL, kind INTEGER NOT NULL, last INTEGER NOT NULL,
                               PRIMARY KEY(app,kind)) WITHOUT ROWID;
         CREATE TABLE rule(id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, path TEXT NOT NULL COLLATE NOCASE,
                           value INTEGER NOT NULL DEFAULT 0, -- priority: control::Prio
                           undo INTEGER,                     -- priority: the class before
                           origin INTEGER,                   -- rule it was extended from (moved app)
                           made INTEGER NOT NULL, UNIQUE(kind,path));
         -- kind: events::Kind. app: app.id or NULL. key: what makes two events the same thing (merging).
         -- until: end, or = t. detail: lines 'Label: value'. n: how many were merged.
         CREATE TABLE event(id INTEGER PRIMARY KEY, t INTEGER NOT NULL, until INTEGER NOT NULL,
                            kind INTEGER NOT NULL, app INTEGER, key TEXT NOT NULL, subject TEXT NOT NULL,
                            detail TEXT NOT NULL, n INTEGER NOT NULL, read INTEGER NOT NULL);
         CREATE INDEX event_t ON event(t);
         CREATE INDEX event_key ON event(kind,key,t);
         CREATE INDEX event_unread ON event(id) WHERE read=0;
         -- What the detectors saw last. The row (src,'') says that src has had its silent first run.
         CREATE TABLE baseline(src TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
                               PRIMARY KEY(src,key)) WITHOUT ROWID;
         -- One row per drive and day, and one more whenever state or errors change. NULL: the drive does not say.
         CREATE TABLE disk_health(dev INTEGER NOT NULL, t INTEGER NOT NULL, state INTEGER NOT NULL,
                                  temp_c INTEGER, wear INTEGER, spare INTEGER, hours INTEGER, written INTEGER,
                                  errors INTEGER, PRIMARY KEY(dev,t)) WITHOUT ROWID;
         -- Hourly, kept forever. dev is a device row of kind 2 (recorder::DEV_VOLUME).
         CREATE TABLE space(dev INTEGER NOT NULL, t INTEGER NOT NULL, free INTEGER NOT NULL,
                            total INTEGER NOT NULL, PRIMARY KEY(dev,t)) WITHOUT ROWID;
        ",
    );
    for table in ["s1", "m1", "m5"] {
        for col in COLS_2 {
            sql += &format!("ALTER TABLE {table} ADD COLUMN {col} INTEGER;");
        }
    }
    let cols = [&COLS_1[..], &COLS_2].concat();
    for table in ["m1", "m5"] {
        sql += &format!("DROP INDEX {table}_sys; {}", sys_index(table, &cols));
    }
    sql
}

fn with(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// An existence check that fails counts as "in use".
fn taken(p: &Path) -> bool {
    p.try_exists().unwrap_or(true)
}

/// A name for the history at `path` when another takes its place. `rename` replaces an existing file on
/// Windows, so one is looked for that is not in use, also not by a log.
fn free_name(path: &Path, stamp: &str) -> Result<PathBuf> {
    (1..1000)
        .map(|k| {
            let tail = if k == 1 {
                String::new()
            } else {
                format!("-{k}")
            };
            path.with_file_name(format!("history.damaged-{stamp}{tail}.db"))
        })
        .find(|kept| !["", "-wal", "-shm"].iter().any(|s| taken(&with(kept, s))))
        .ok_or_else(|| io_err(t!("no free name for the old history file")))
}

/// Moves a damaged database and its `-wal` and `-shm` files to a name that is not in use and returns the new
/// path of the main file. On an error every file is back under its old name.
fn set_aside(path: &Path, stamp: &str) -> Result<PathBuf> {
    let kept = free_name(path, stamp)?;
    move_all(path, &kept)?;
    Ok(kept)
}

/// Renames a database with its `-wal` and `-shm` files. On an error every file is back under its old name.
fn move_all(from: &Path, to: &Path) -> Result<()> {
    // The main file goes last: if a step fails, the database is still where it was.
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for suffix in ["-wal", "-shm", ""] {
        let (src, dst) = (with(from, suffix), with(to, suffix));
        if !taken(&src) {
            continue;
        }
        if let Err(e) = fs::rename(&src, &dst) {
            for (src, dst) in moved.iter().rev() {
                let _ = fs::rename(dst, src);
            }
            return Err(io_err(e));
        }
        moved.push((src, dst));
    }
    Ok(())
}

/// The history as it was before another version of the program was started.
#[derive(Debug, Clone, Copy, Default)]
pub struct Before {
    /// `None`: there was none. 0: it is damaged, or is not ours.
    version: Option<i64>,
    /// When its copy was made, if there is one from an earlier time.
    copied: Option<SystemTime>,
}

impl Before {
    /// `dir` is held, and no copy of the program runs. An error: it cannot be read now, which says
    /// nothing about it. Then nothing may happen to it either.
    pub fn look(dir: &Path) -> Result<Before> {
        let path = dir.join(FILE);
        if !taken(&path) {
            return Ok(Before::default());
        }
        let version = version_or_damaged(&path)?;
        Ok(Before {
            version: Some(version),
            copied: modified(&backup_path(&path, version, "bak"))?,
        })
    }

    /// This program can use it only after changing it.
    pub fn goes_up(&self) -> bool {
        self.version.is_some_and(|v| (1..VERSION).contains(&v))
    }
}

/// `None`: it is not there.
fn modified(path: &Path) -> Result<Option<SystemTime>> {
    match fs::metadata(path).and_then(|m| m.modified()) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        time => time.map(Some).map_err(io_err),
    }
}

/// Of a file that is not changed by it. 0: not ours.
fn version_of(path: &Path) -> Result<i64> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let number = |name: &str| conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0));
    let id: i64 = number("application_id")?;
    if id != APP_ID {
        return Ok(0);
    }
    number("user_version")
}

/// The same with 0 also for a damaged file. An error: it cannot be read now.
fn version_or_damaged(path: &Path) -> Result<i64> {
    match version_of(path) {
        Err(e) if Db::is_corruption(&e) => Ok(0),
        version => version,
    }
}

/// Gives an older program back the history it can read, after this one has changed it: the copy from before
/// the change. The newer file is set aside and never deleted; what was recorded since the change is only in
/// there, and its new path is returned. `dir` is held, and no copy of the program runs.
///
/// There is a whole `history.db` at every moment, since a program that starts and finds none begins a new
/// one. Ended in the middle, by a kill or a power cut, it is
/// - up to the last step the newer file, with the copy still beside it, and perhaps a second name for it;
/// - after that the older one, which a newer program just changes again.
///
/// So nobody has to clean up anything. An error means that `history.db` is still the newer file.
pub fn go_back(dir: &Path, before: Before) -> Result<Option<PathBuf>> {
    let path = dir.join(FILE);
    let Some(was) = before.version.filter(|_| taken(&path)) else {
        return Ok(None);
    };
    // A copy that was cut off. The older program never writes one of this version, so it would stay.
    for ext in ["tmp", "tmp-journal"] {
        let _ = remove_if_there(&backup_path(&path, was, ext));
    }
    match version_of(&path) {
        Ok(now) if now > was => {}
        Err(e) if was > 0 => return Err(e),
        _ => return Ok(None),
    }
    // First, as a log belongs to the name and would be read into the older file.
    let (conn, busy) = empty_log(&path)?;
    let sql = "SELECT value FROM meta WHERE key='recovered_from'";
    let first: Option<String> = conn.query_row(sql, [], |r| r.get(0)).optional()?;
    conn.close().map_err(|(_, e)| e)?;
    if busy || log_size(&path)? > 0 {
        return Err(io_err(t!("another program is using the history")));
    }
    let copy = backup_path(&path, was, "bak");
    let made = modified(&copy)?.filter(|made| Some(*made) != before.copied);
    let back = if made.is_some() && version_of(&copy)? == was {
        Some(copy)
    } else {
        // It was not changed but began anew, because the newer program took it for damaged and kept it. The
        // older one had it open, so it gets it back and judges for itself.
        let first = first.as_deref().and_then(|f| Path::new(f).file_name());
        match first.map(|f| path.with_file_name(f)).filter(|f| taken(f)) {
            Some(first) if version_or_damaged(&first)? == was => {
                // As that one would do. Without a log it comes back in one step.
                let _ = empty_log(&first);
                Some(first)
            }
            _ => None,
        }
    };
    let kept = free_name(&path, &stamp(unix_now()))?;
    let back = match back {
        Some(back) if log_size(&back)? == 0 => back,
        // More than one file, or nothing to give back: here alone it is not done in one step.
        back => {
            move_all(&path, &kept)?;
            if let Some(back) = back {
                move_all(&back, &path).inspect_err(|_| {
                    let _ = move_all(&kept, &path);
                })?;
            }
            return Ok(Some(kept));
        }
    };
    // A second name for the same file. ReFS may not have that.
    fs::hard_link(&path, &kept)
        .or_else(|_| {
            fs::copy(&path, &kept)?;
            fs::OpenOptions::new().write(true).open(&kept)?.sync_all()
        })
        .and_then(|()| fs::rename(&back, &path))
        .map_err(|e| {
            let _ = remove_if_there(&kept);
            io_err(e)
        })?;
    for suffix in ["-wal", "-shm"] {
        let _ = remove_if_there(&with(&back, suffix)); // empty
    }
    Ok(Some(kept))
}

/// Copies what is in the log into the file. True if somebody was in the way.
fn empty_log(path: &Path) -> Result<(Connection, bool)> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    Ok((conn, busy != 0))
}

fn log_size(path: &Path) -> Result<u64> {
    match fs::metadata(with(path, "-wal")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        log => log.map(|m| m.len()).map_err(io_err),
    }
}

/// `YYYYMMDD-HHMMSS` in UTC.
fn stamp(unix: u64) -> String {
    let (days, s) = ((unix / 86_400) as i64, unix % 86_400);
    // Days to a calendar date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn io_err(e: impl ToString) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CANTOPEN), Some(e.to_string()))
}

fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

/// Size of a database file plus its write-ahead log.
fn file_size(path: &Path) -> u64 {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let size = |p: &Path| fs::metadata(p).map_or(0, |m| m.len());
    size(path) + size(Path::new(&wal))
}

/// Free space of the disk that holds `dir`, for this user. `None` if Windows does not say.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(n) = tests::FREE.get() {
        return Some(n);
    }
    let dir = HSTRING::from(dir.as_os_str());
    let mut free = 0u64;
    // SAFETY: `free` outlives the call.
    unsafe { GetDiskFreeSpaceExW(&dir, Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Start of the `step`-second bucket that holds `t`.
fn floor(t: i64, step: i64) -> i64 {
    t.saturating_sub(t.rem_euclid(step))
}

fn int(r: &rusqlite::Row, i: usize) -> Option<i64> {
    match r.get_ref(i) {
        Ok(ValueRef::Integer(v)) => Some(v),
        _ => None,
    }
}

fn real(r: &rusqlite::Row, i: usize) -> Option<f64> {
    match r.get_ref(i) {
        Ok(ValueRef::Integer(v)) => Some(v as f64),
        Ok(ValueRef::Real(v)) => Some(v),
        _ => None,
    }
}

fn blob(r: &rusqlite::Row, i: usize) -> Vec<u8> {
    match r.get_ref(i) {
        Ok(ValueRef::Blob(b)) => b.to_vec(),
        _ => Vec::new(),
    }
}

fn row_n(r: &rusqlite::Row, i: usize) -> u32 {
    int(r, i).and_then(|n| u32::try_from(n).ok()).unwrap_or(0)
}

/// Text of a `meta` value. Settings are stored as text, the database's own values as numbers.
fn text(v: ValueRef) -> Option<String> {
    match v {
        ValueRef::Text(s) => Some(String::from_utf8_lossy(s).into_owned()),
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        _ => None,
    }
}

/// `meta` value if it is an integer. Anything else reads as missing, which is always the safe side.
fn meta_int(conn: &Connection, key: &str) -> Result<Option<i64>> {
    let v = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| {
            Ok(int(r, 0))
        })
        .optional()?;
    Ok(v.flatten())
}

fn set_meta(conn: &Connection, key: &str, v: impl rusqlite::ToSql) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
        (key, v),
    )?;
    Ok(())
}

/// Lowers a rollup mark to `to` if it is above it.
fn lower_mark(conn: &Connection, key: &str, to: i64) -> Result<()> {
    conn.execute(
        "UPDATE meta SET value=?2 WHERE key=?1 AND value>?2",
        (key, to),
    )?;
    Ok(())
}

/// Column list shared by every read and write of a level table.
fn cols() -> String {
    format!("t,n,{},dev,apps", SYS_COLS.join(","))
}

/// What a graph reads: the value, the value weighted for the average, and the peak.
fn columns(measure: Measure) -> (&'static str, &'static str, &'static str) {
    match measure {
        Measure::Cpu => ("cpu", "cpu*n", "coalesce(cpu_pk,cpu)"),
        Measure::Mem => ("mem", "mem*n", "coalesce(mem_pk,mem)"),
        Measure::Gpu => ("gpu", "gpu*n", "coalesce(gpu_pk,gpu)"),
        Measure::Procs => ("procs", "procs*n", "coalesce(procs_pk,procs)"),
        Measure::Disk => (
            "disk_r+disk_w",
            "disk_r+disk_w",
            "coalesce(disk_pk,(disk_r+disk_w)*1.0/n)",
        ),
        Measure::Net => (
            "net_rx+net_tx",
            "net_rx+net_tx",
            "coalesce(net_pk,(net_rx+net_tx)*1.0/n)",
        ),
        Measure::Temp => (
            "cpu_temp",
            "cpu_temp*n",
            "coalesce(cpu_temp_pk,cpu_temp)",
        ),
        // Only the CPU has to be known: a part that is not is left out of the sum.
        Measure::Power => (
            "e_cpu",
            "e_cpu+coalesce(e_gpu,0)+coalesce(e_est,0)+coalesce(e_loss,0)",
            "coalesce(power_pk,(e_cpu+coalesce(e_gpu,0)+coalesce(e_est,0)+coalesce(e_loss,0))*1.0/n)",
        ),
    }
}

/// Seconds from `from` to `to`, and into how many buckets a graph cuts them. `None` for nothing.
fn steps(level: Level, from: i64, to: i64, buckets: u32) -> Option<(i128, i128)> {
    let span = i128::from(to) - i128::from(from);
    // No more buckets than the range can have rows.
    let secs = i128::from(level.secs());
    let most = ((span + secs - 1) / secs).min(MAX_BUCKETS);
    (span > 0 && buckets > 0).then(|| (span, i128::from(buckets).min(most)))
}

/// What a graph reads from: the index over the system columns and `dev` where the level has one.
pub(crate) fn graph_source(level: Level) -> String {
    match level {
        Level::S1 => "s1".to_owned(),
        _ => format!("{0} INDEXED BY {0}_sys", level.table()), // lang: no
    }
}

/// Reads a row without trusting the file: a value of the wrong type reads as unknown, never as an error,
/// so one bad row cannot stop a rollup or a query.
fn read_rows(conn: &Connection, level: Level, from: i64, to: i64, limit: i64) -> Result<Vec<Row>> {
    let table = level.table();
    let sql = format!(
        "SELECT {},(SELECT d.apps FROM {table}_dev d WHERE d.t={table}.t) FROM {table}
         WHERE t>=?1 AND t<?2 ORDER BY t LIMIT ?3",
        cols()
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query((from, to, limit))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let Some(t) = int(r, 0) else { continue };
        let mut sys = SysVals {
            n: row_n(r, 1),
            ..SysVals::default()
        };
        for (i, v) in sys.v.iter_mut().enumerate() {
            *v = int(r, 2 + i).and_then(|x| u64::try_from(x).ok());
        }
        out.push(Row {
            t,
            sys,
            dev: blob(r, 2 + NS),
            apps: blob(r, 3 + NS),
            by_dev: blob(r, 4 + NS),
        });
    }
    Ok(out)
}

/// Writes rows. With `keep_larger`, a stored row that covers more recording than the new one is kept.
fn put_rows(conn: &Connection, level: Level, rows: &[Row], keep_larger: bool) -> Result<()> {
    let table = level.table();
    let marks = vec!["?"; NS + 4].join(",");
    let sql = if keep_larger {
        let set: Vec<String> = cols()
            .split(',')
            .skip(1)
            .map(|c| format!("{c}=excluded.{c}"))
            .collect();
        format!(
            "INSERT INTO {table}({}) VALUES({marks}) ON CONFLICT(t) DO UPDATE SET {}
             WHERE excluded.n>={table}.n",
            cols(),
            set.join(",")
        )
    } else {
        format!("INSERT OR REPLACE INTO {table}({}) VALUES({marks})", cols())
    };
    let mut stmt = conn.prepare_cached(&sql)?;
    let sql = format!("INSERT OR REPLACE INTO {table}_dev(t,apps) VALUES(?1,?2)");
    let mut by_dev = conn.prepare_cached(&sql)?;
    let mut no_dev = conn.prepare_cached(&format!("DELETE FROM {table}_dev WHERE t=?1"))?;
    for row in rows {
        stmt.raw_bind_parameter(1, row.t)?;
        stmt.raw_bind_parameter(2, row.sys.n)?;
        for (i, v) in row.sys.v.iter().enumerate() {
            // SQLite integers are signed.
            stmt.raw_bind_parameter(3 + i, v.map(|v| i64::try_from(v).unwrap_or(i64::MAX)))?;
        }
        stmt.raw_bind_parameter(3 + NS, &row.dev)?;
        stmt.raw_bind_parameter(4 + NS, &row.apps)?;
        if stmt.raw_execute()? == 0 {
            continue; // the stored row was kept
        }
        if row.by_dev.is_empty() {
            no_dev.execute([row.t])?;
        } else {
            by_dev.execute((row.t, &row.by_dev))?;
        }
    }
    Ok(())
}

/// Rolls complete buckets of `src` that end at or before `limit` into `dst`, starting at the mark of `dst`,
/// and returns the new mark. One bucket of rows is in memory at a time.
fn roll_level(conn: &Connection, src: Level, dst: Level, limit: i64) -> Result<i64> {
    let key = if dst == Level::M1 {
        "m1_done"
    } else {
        "m5_done"
    };
    let step = dst.secs();
    let mark = meta_int(conn, key)?;
    let mut cursor = mark.unwrap_or(i64::MIN);
    let next_sql = format!("SELECT min(t) FROM {} WHERE t>=?1 AND t<?2", src.table());
    let mut done = false;
    for _ in 0..ROLL_MAX {
        let next = conn
            .prepare_cached(&next_sql)?
            .query_row((cursor, limit), |r| Ok(int(r, 0)))?;
        let Some(t) = next else {
            done = true;
            break;
        };
        let bucket = floor(t, step);
        let rows = read_rows(conn, src, bucket, bucket.saturating_add(step), step)?;
        put_rows(conn, dst, &[rollup(&rows, bucket, src == Level::S1)], true)?;
        if dst == Level::M1 {
            // A minute row was written, so its 5-minute bucket has to be rolled again.
            lower_mark(conn, "m5_done", floor(bucket, 300))?;
        } else {
            // A 5-minute row was written, so its day has to be added up again.
            lower_mark(conn, "days_done", floor(bucket, 86_400))?;
        }
        cursor = bucket.saturating_add(step);
    }
    // With nothing left below `limit`, everything below it is rolled up. The mark never moves back here:
    // only a write below it lowers it.
    let new = if done { cursor.max(limit) } else { cursor };
    if mark != Some(new) {
        set_meta(conn, key, new)?;
    }
    Ok(new)
}

/// Puts the sum of `part` into the last row and empties it.
fn close_part(out: &mut [Row], part: &mut Vec<Vec<u8>>) {
    if let Some(last) = out.last_mut() {
        last.by_dev = roll_use(part.iter().map(|p| &p[..]));
    }
    part.clear();
}

/// One stored app: id, path, name, publisher.
pub type AppRow = (u32, String, Option<String>, Option<String>);

/// What else is stored about an app.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct StoredFacts {
    pub id: u32,
    pub sign: Sign,
    pub signer: String,
    pub package: String,
    pub first_seen: i64,
    /// 0 when it is not known.
    pub last_seen: i64,
    /// Size and modified time of the file the facts are from.
    pub stamp: Option<(u64, i64)>,
}

/// ID of the device, added if it is new. The stored name follows the latest one given.
pub fn device_id(c: &Connection, kind: u8, key: &str, name: &str) -> Result<u32> {
    c.query_row(
        "INSERT INTO device(kind,key,name) VALUES(?1,?2,?3)
         ON CONFLICT(kind,key) DO UPDATE SET name=excluded.name RETURNING id",
        (kind, key, name),
        |r| r.get(0),
    )
}

/// The seconds that `KEEP` stands for. `None`, also for what is not understood: nothing is deleted.
pub fn keep_seconds(setting: &str) -> Option<i64> {
    let months = setting.ends_with('m');
    let n: i64 = setting.strip_suffix(['d', 'm'])?.parse().ok()?;
    // A month is a twelfth of a year.
    let one = if months { 2_629_800 } else { 86_400 };
    (1..=999).contains(&n).then(|| n * one)
}

/// Where the days begin that are kept: only whole days go, or a total would lose a part of its day.
fn keep_from(c: &Connection, now: i64) -> Result<Option<i64>> {
    let kept = c
        .query_row("SELECT value FROM meta WHERE key=?1", [KEEP], |r| {
            Ok(text(r.get_ref(0)?))
        })
        .optional()?;
    let keep = kept.flatten().and_then(|s| keep_seconds(&s));
    Ok(keep.map(|keep| floor(now.saturating_sub(keep), 86_400)))
}

/// Deletes at once what `KEEP` does not keep, of the same tables as `clear_history`, and the copies
/// from before an upgrade, which hold it too. Not inside a transaction.
pub fn delete_old(c: &Connection, now: i64) -> Result<()> {
    let Some(from) = keep_from(c, now)? else {
        return Ok(());
    };
    let tx = c.unchecked_transaction()?;
    for table in ["s1", "m1", "m5", "s1_dev", "m1_dev", "m5_dev", "space"] {
        tx.execute(&format!("DELETE FROM {table} WHERE t<?1"), [from])?;
    }
    tx.execute("DELETE FROM app_day WHERE day<?1", [from / 86_400])?;
    tx.commit()?;
    delete_backups(c)?;
    c.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
}

/// Deletes the rows of every level and of `space`, and the copies from before an upgrade, and makes the file
/// smaller. Apps, devices, events, disk health, rules and settings stay. Not inside a transaction.
pub fn clear_history(c: &Connection) -> Result<()> {
    let tx = c.unchecked_transaction()?;
    tx.execute_batch(
        "DELETE FROM s1; DELETE FROM m1; DELETE FROM m5; DELETE FROM space;
         DELETE FROM s1_dev; DELETE FROM m1_dev; DELETE FROM m5_dev;
         DELETE FROM app_day; DELETE FROM meta WHERE key='days_done';",
    )?;
    tx.commit()?;
    delete_backups(c)?;
    c.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
}

fn delete_backups(c: &Connection) -> Result<()> {
    if let Some(path) = c.path().map(Path::new) {
        for version in 1..VERSION {
            for ext in ["tmp", "bak"] {
                remove_if_there(&backup_path(path, version, ext)).map_err(io_err)?;
            }
        }
    }
    Ok(())
}

impl Db {
    /// The connection, for the SQL of other modules: see `recorder::DbJob`.
    pub fn conn(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn load_apps(&self) -> Result<Vec<AppRow>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id,path,name,publisher FROM app ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect()
    }

    /// Inserting the same ID and path again does nothing. An ID or path that is already stored with a
    /// different partner is an error, since stored history refers to the ID.
    pub fn insert_app(&self, id: u32, path: &str, now: i64) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO app(id,path,first_seen) SELECT ?1,?2,?3
             WHERE NOT EXISTS (SELECT 1 FROM app WHERE id=?1 AND path=?2)",
            )?
            .execute((id, path, now))?;
        Ok(())
    }

    /// Everything that was read from the app's file, in one step, so it all belongs to the same content.
    pub fn set_facts(&self, id: u32, f: &Facts) -> Result<()> {
        let some = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        self.conn
            .prepare_cached(
                "UPDATE app SET name=?2, publisher=?3, file_size=?4, file_mtime=?5, sign=?6, signer=?7,
                 country=?8, package=?9, sha256=?10, version=?11 WHERE id=?1",
            )?
            .execute((
                id,
                &f.name,
                &f.company,
                i64::try_from(f.size).unwrap_or(i64::MAX),
                f.mtime,
                f.sign.stored(),
                some(&f.signer),
                some(&f.country),
                some(&f.package),
                f.sha256,
                some(&f.version),
            ))?;
        Ok(())
    }

    pub fn load_facts(&self) -> Result<Vec<StoredFacts>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,sign,signer,package,first_seen,last_seen,file_size,file_mtime FROM app",
        )?;
        let rows = stmt.query_map([], |r| {
            let words = |i| r.get_ref(i).ok().and_then(text).unwrap_or_default();
            let size = int(r, 6).and_then(|v| u64::try_from(v).ok());
            Ok(StoredFacts {
                id: r.get(0)?,
                sign: Sign::from_stored(int(r, 1)),
                signer: words(2),
                package: words(3),
                first_seen: int(r, 4).unwrap_or(0),
                last_seen: int(r, 5).unwrap_or(0),
                stamp: size.zip(int(r, 7)),
            })
        })?;
        rows.collect()
    }

    /// Sets `last_seen` of these apps, in one transaction.
    pub fn set_last_seen(&mut self, seen: &HashMap<u32, i64>) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached("UPDATE app SET last_seen=?2 WHERE id=?1")?;
            for row in seen {
                stmt.execute(row)?;
            }
        }
        tx.commit()
    }

    /// Stores a rule under the ID it has, as after a recovery.
    pub fn insert_rule(&self, r: &Rule, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO rule(id,kind,path,value,undo,origin,made) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            (r.id, r.kind as i64, &r.path, r.value, r.undo, r.origin, now),
        )?;
        Ok(())
    }

    /// `device_id` on this connection.
    pub fn device_id(&self, kind: u8, key: &str, name: &str) -> Result<u32> {
        device_id(&self.conn, kind, key, name)
    }

    /// One transaction, INSERT OR REPLACE.
    ///
    /// A row at or below a rollup mark (the clock went back, or the row arrived after its minute was rolled
    /// up) lowers the mark to the start of its bucket, so the bucket is rolled again before anything in it can
    /// be deleted. Nothing is deleted here: a clock set to an old year must not erase history.
    pub fn write_rows(&mut self, level: Level, rows: &[Row]) -> Result<()> {
        let Some(first) = rows.iter().map(|r| r.t).min() else {
            return Ok(());
        };
        let tx = self.conn.transaction()?;
        put_rows(&tx, level, rows, false)?;
        if level == Level::S1 {
            lower_mark(&tx, "m1_done", floor(first, 60))?;
        }
        if level != Level::M5 {
            lower_mark(&tx, "m5_done", floor(first, 300))?;
        } else {
            lower_mark(&tx, "days_done", floor(first, 86_400))?;
        }
        tx.commit()
    }

    /// Rolls up, commits, and only then deletes what is both past its keeping time and covered by the
    /// committed rollup marks. After a long stop it catches up over several calls.
    pub fn roll_and_prune(&mut self, now: i64) -> Result<()> {
        self.roll(now)?;
        self.prune(now)
    }

    /// Transaction A: S1 into M1 for minutes that ended 5 seconds ago or earlier, then M1 into M5.
    fn roll(&mut self, now: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        let limit = floor(now.saturating_sub(5), 60);
        let m1_done = roll_level(&tx, Level::S1, Level::M1, limit)?;
        // A 5-minute bucket is complete once all of its minutes are rolled up and it has ended.
        let m5_done = roll_level(&tx, Level::M1, Level::M5, floor(m1_done.min(limit), 300))?;
        totals::fill_days(&tx, m5_done)?;
        tx.commit()
    }

    /// Transaction B. The marks are read back from the database first, so they are committed ones.
    fn prune(&mut self, now: i64) -> Result<()> {
        let marks = [
            (
                Level::S1,
                KEEP_S1,
                PRUNE_S1,
                meta_int(&self.conn, "m1_done")?,
            ),
            (
                Level::M1,
                KEEP_M1,
                PRUNE_M1,
                meta_int(&self.conn, "m5_done")?,
            ),
            (
                Level::M5,
                i64::MAX,
                PRUNE_M5,
                meta_int(&self.conn, "days_done")?,
            ),
        ];
        let from = keep_from(&self.conn, now)?;
        let tx = self.conn.transaction()?;
        for (level, keep, span, done) in marks {
            // The coarsest level is kept for good, unless the user wants it otherwise.
            if level == Level::M5 && from.is_none() {
                continue;
            }
            // No mark means nothing is known to be rolled up, so nothing may go.
            let Some(done) = done else { continue };
            let table = level.table();
            let oldest = tx.query_row(&format!("SELECT min(t) FROM {table}"), [], |r| {
                Ok(int(r, 0))
            })?;
            let Some(oldest) = oldest else { continue };
            let bound = now
                .saturating_sub(keep)
                .max(from.unwrap_or(i64::MIN))
                .min(done)
                .min(oldest.saturating_add(span));
            let bound = match level {
                Level::M5 => floor(bound, 86_400),
                _ => bound,
            };
            let gone = tx.execute(&format!("DELETE FROM {table} WHERE t<?1"), [bound])?;
            if level == Level::M5 && gone > 0 {
                tx.execute("DELETE FROM space WHERE t<?1", [bound])?;
                tx.execute("DELETE FROM app_day WHERE day<?1", [bound / 86_400])?;
            }
            tx.execute(&format!("DELETE FROM {table}_dev WHERE t<?1"), [bound])?;
        }
        tx.commit()
    }

    /// Oldest and newest `t` per level, in `Level` order.
    pub fn bounds(&self) -> Result<[Option<(i64, i64)>; 3]> {
        let mut out = [None; 3];
        for (o, level) in out.iter_mut().zip([Level::S1, Level::M1, Level::M5]) {
            let t = level.table();
            // Two separate lookups: `min` and `max` in one SELECT would read the whole table.
            *o = self.conn.query_row(
                &format!("SELECT (SELECT min(t) FROM {t}), (SELECT max(t) FROM {t})"),
                [],
                |r| Ok(int(r, 0).zip(int(r, 1))),
            )?;
        }
        Ok(out)
    }

    /// `bounds` of the rows in which `measure` has a value, for `device` as in `graph`.
    pub fn bounds_of(
        &self,
        measure: Measure,
        device: Option<u32>,
    ) -> Result<[Option<(i64, i64)>; 3]> {
        let all = self.bounds()?;
        let mut out = [None; 3];
        // From the coarsest on, which holds the oldest: a finer level need not be searched for what
        // came before the first value there, nor for what is rolled up and has none.
        let mut since = i64::MIN;
        for level in [Level::M5, Level::M1, Level::S1] {
            let Some((_, newest)) = all[level as usize] else {
                continue;
            };
            let first = self.first(level, since, measure, device)?;
            out[level as usize] = first.map(|t| (t, newest));
            since = first.unwrap_or(since.max(newest.saturating_add(level.secs())));
        }
        Ok(out)
    }

    /// The first row from `since` on in which `measure` has a value.
    fn first(
        &self,
        level: Level,
        since: i64,
        measure: Measure,
        device: Option<u32>,
    ) -> Result<Option<i64>> {
        let from = graph_source(level);
        let (Some(id), Measure::Disk | Measure::Gpu | Measure::Temp) = (device, measure) else {
            let val = columns(measure).0;
            let sql = format!(
                "SELECT t FROM {from} WHERE t>=?1 AND {val} IS NOT NULL ORDER BY t LIMIT 1"
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            return stmt.query_row([since], |r| r.get(0)).optional();
        };
        let sql = format!("SELECT t,dev FROM {from} WHERE t>=?1 ORDER BY t");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query([since])?;
        while let Some(r) = rows.next()? {
            let (Some(t), Ok(ValueRef::Blob(bytes))) = (int(r, 0), r.get_ref(1)) else {
                continue;
            };
            let devs = pack::decode(bytes).map(|d| d.1).unwrap_or_default();
            let known = |e: &Entry| measure != Measure::Temp || e.mask >> D_TEMP & 1 == 1;
            if devs.iter().any(|e| e.id == id && known(e)) {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }

    /// `graph` for each of `parts`, which are from, to and the most points, in time order.
    pub fn graph_parts(
        &self,
        level: Level,
        parts: &[(i64, i64, u32)],
        measure: Measure,
        device: Option<u32>,
    ) -> Result<Vec<Pt>> {
        let mut out = Vec::new();
        for &(from, to, buckets) in parts {
            out.extend(self.graph(level, from, to, buckets, measure, device)?);
        }
        Ok(out)
    }

    /// Disk and Net plot read plus write and received plus sent, Temp the CPU, Power everything together in
    /// 0.1 W. `device` reads one entry of the packed `dev` list; it counts for Disk, GPU and Temp.
    ///
    /// One point per bucket that has data, at most 4096. `avg` is the average weighted by seconds (for Disk
    /// and Net the bytes per second), `peak` the highest stored peak, `n` the seconds of recording with a
    /// known value. Unknown values give no point.
    pub fn graph(
        &self,
        level: Level,
        from: i64,
        to: i64,
        buckets: u32,
        measure: Measure,
        device: Option<u32>,
    ) -> Result<Vec<Pt>> {
        let Some((span, buckets)) = steps(level, from, to, buckets) else {
            return Ok(Vec::new());
        };
        if let (Some(id), Measure::Disk | Measure::Gpu | Measure::Temp) = (device, measure) {
            return self.graph_device(level, from, to, (span, buckets), measure, id);
        }
        self.graph_of(level, from, (span, buckets), columns(measure))
    }

    /// What was sent and what was received, in bytes per second, each as `graph` gives their sum
    /// for the stretches `parts`. `peak` is the highest average of a stored row.
    pub fn graph_ways(&self, level: Level, parts: &[(i64, i64, u32)]) -> Result<[Vec<Pt>; 2]> {
        let mut out = [Vec::new(), Vec::new()];
        for &(from, to, buckets) in parts {
            let Some(steps) = steps(level, from, to, buckets) else {
                continue;
            };
            let sent = ("net_tx", "net_tx", "net_tx*1.0/n");
            let got = ("net_rx", "net_rx", "net_rx*1.0/n");
            for (out, columns) in out.iter_mut().zip([sent, got]) {
                out.extend(self.graph_of(level, from, steps, columns)?);
            }
        }
        Ok(out)
    }

    /// `graph` for the value, the sum and the peak that `columns` gives as SQL.
    fn graph_of(
        &self,
        level: Level,
        from: i64,
        (span, buckets): (i128, i128),
        (val, num, peak): (&str, &str, &str),
    ) -> Result<Vec<Pt>> {
        // One aggregate per bucket: the rows are read in key order inside SQLite, with no sort and no
        // per-row call. `total` cannot overflow.
        let sql = format!(
            "SELECT min(t), total({num})/sum(n), max({peak}), sum(n) FROM {}
             WHERE t>=?1 AND t<?2 AND {val} IS NOT NULL",
            graph_source(level)
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        // First time of bucket `b`: the smallest t with (t-from)*buckets/span >= b.
        let edge = |b: i128| (i128::from(from) + (b * span + buckets - 1) / buckets) as i64;
        let mut out = Vec::new();
        for b in 0..buckets {
            let pt = stmt.query_row((edge(b), edge(b + 1)), |r| {
                Ok((int(r, 0), real(r, 1), real(r, 2), int(r, 3)))
            })?;
            if let (Some(t), Some(avg), Some(peak), Some(n)) = pt {
                out.push(Pt {
                    t,
                    avg,
                    peak,
                    n: u32::try_from(n).unwrap_or(u32::MAX),
                });
            }
        }
        Ok(out)
    }

    /// One device: the `dev` lists in range are decoded and bucketed here. Rows without the device give no point.
    fn graph_device(
        &self,
        level: Level,
        from: i64,
        to: i64,
        (span, buckets): (i128, i128),
        measure: Measure,
        id: u32,
    ) -> Result<Vec<Pt>> {
        let sql = format!(
            "SELECT t,n,dev FROM {} WHERE t>=?1 AND t<?2 ORDER BY t",
            graph_source(level)
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query((from, to))?;
        let mut out: Vec<Pt> = Vec::new();
        // Bucket of the last point in `out`, and its weighted sum.
        let (mut cur, mut sum) = (-1i128, 0f64);
        let close = |out: &mut Vec<Pt>, sum: f64| {
            if let Some(p) = out.last_mut() {
                p.avg = sum / f64::from(p.n);
            }
        };
        while let Some(r) = rows.next()? {
            let (Some(t), n) = (int(r, 0), row_n(r, 1)) else {
                continue;
            };
            let Ok(ValueRef::Blob(bytes)) = r.get_ref(2) else {
                continue;
            };
            let Ok((_, entries)) = pack::decode(bytes) else {
                continue;
            };
            let Some(e) = entries.iter().find(|e| e.id == id) else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let (weighted, peak) = match measure {
                Measure::Disk => {
                    let v = (e.v[D_DISK_R] + e.v[D_DISK_W]) as f64;
                    (v, dev_peak(e, D_DISK_PK, n) as f64)
                }
                // Missing is unknown here, not zero.
                Measure::Temp if e.mask >> D_TEMP & 1 == 0 => continue,
                Measure::Temp => {
                    let v = e.v[D_TEMP] as f64;
                    (v * f64::from(n), dev_peak(e, D_TEMP_PK, n) as f64)
                }
                _ => {
                    let v = e.v[D_GPU] as f64;
                    (v * f64::from(n), dev_peak(e, D_GPU_PK, n) as f64)
                }
            };
            let b = (i128::from(t) - i128::from(from)) * buckets / span;
            if b != cur {
                close(&mut out, sum);
                (cur, sum) = (b, 0.0);
                out.push(Pt {
                    t,
                    avg: 0.0,
                    peak,
                    n: 0,
                });
            }
            sum += weighted;
            if let Some(p) = out.last_mut() {
                p.peak = p.peak.max(peak);
                p.n = p.n.saturating_add(n);
            }
        }
        close(&mut out, sum);
        Ok(out)
    }

    /// At S1 every row in range, at most 3 hours of them. At M1 and M5 at most `max_rows` rows, one from
    /// each equal part of the range.
    pub fn rows(&self, level: Level, from: i64, to: i64, max_rows: u32) -> Result<Vec<Row>> {
        if level == Level::S1 {
            return read_rows(&self.conn, level, from, to, MAX_S1_ROWS);
        }
        // shortcut: mini graphs on long ranges sample rows instead of aggregating them, upgrade if spikes are missed
        let span = i128::from(to) - i128::from(from);
        let parts = i128::from(max_rows).min(MAX_BUCKETS);
        let edge = |i: i128| (i128::from(from) + span * i / parts) as i64;
        let mut out = Vec::new();
        if span > 0 {
            for i in 0..parts {
                out.extend(read_rows(&self.conn, level, edge(i), edge(i + 1), 1)?);
            }
        }
        Ok(out)
    }

    /// What apps did with one device: a row for each `width` seconds in which that is known, which is the
    /// sum of all rows of `level` in them and has the time of the last one. Only `by_dev` is filled.
    pub fn dev_rows(
        &self,
        level: Level,
        from: i64,
        to: i64,
        dev: u32,
        width: i64,
    ) -> Result<Vec<Row>> {
        let sql = format!(
            "SELECT t,apps FROM {}_dev WHERE t>=?1 AND t<?2 ORDER BY t",
            level.table()
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query((from, to))?;
        let mut out: Vec<Row> = Vec::new();
        let mut part: Vec<Vec<u8>> = Vec::new();
        let width = width.max(1);
        while let Some(r) = rows.next()? {
            let (Some(t), Some(one)) = (int(r, 0), pack::use_of(&blob(r, 1), dev)) else {
                continue;
            };
            match out.last_mut() {
                Some(last) if last.t.div_euclid(width) == t.div_euclid(width) => last.t = t,
                _ => {
                    close_part(&mut out, &mut part);
                    out.push(Row {
                        t,
                        ..Row::default()
                    });
                }
            }
            part.push(pack::encode_use(&[one]));
        }
        close_part(&mut out, &mut part);
        Ok(out)
    }

    /// The row whose step holds `t`, with its complete app list. The list is empty if it cannot be decoded.
    pub fn moment(&self, level: Level, t: i64) -> Result<Option<(Row, Vec<Entry>)>> {
        if level != Level::S1 {
            let start = floor(t, level.secs());
            let row = read_rows(&self.conn, level, start, start.saturating_add(1), 1)?.pop();
            return Ok(row.map(|r| {
                let entries = pack::decode(&r.apps).map(|d| d.1).unwrap_or_default();
                (r, entries)
            }));
        }
        // A full list is written every minute, so 61 rows always reach back to one. `reconstruct` starts
        // again at each full list it meets.
        let mut rows = read_rows(
            &self.conn,
            level,
            t.saturating_sub(60),
            t.saturating_add(1),
            61,
        )?;
        if rows.last().is_none_or(|r| r.t != t) {
            return Ok(None);
        }
        let entries = reconstruct(&rows, true).pop().unwrap_or_default();
        Ok(rows.pop().map(|r| (r, entries)))
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let v = self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| {
                Ok(text(r.get_ref(0)?))
            })
            .optional()?;
        Ok(v.flatten())
    }

    /// Everything in `meta`, the keys the database keeps for itself included.
    pub fn all_settings(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self.conn.prepare("SELECT key,value FROM meta")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, text(r.get_ref(1)?))))?;
        rows.filter_map(|r| r.map(|(k, v)| Some((k, v?))).transpose())
            .collect()
    }

    /// The keys the database keeps for itself (`RESERVED`) are refused: a wrong rollup mark would let history
    /// be deleted before it is rolled up.
    pub fn set_setting(&self, key: &str, v: &str) -> Result<()> {
        if RESERVED.contains(&key) {
            return Err(rusqlite::Error::InvalidParameterName(key.to_owned()));
        }
        set_meta(&self.conn, key, v)
    }

    /// Size of the database file plus its write-ahead log.
    pub fn size_bytes(&self) -> u64 {
        file_size(&self.path)
    }

    /// Marks the stop as clean, so the next start does not have to read the whole file to check it.
    pub fn close_clean(self) {
        if set_meta(&self.conn, "clean", 1).is_ok() {
            let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        }
    }

    /// For damage found while running (`is_corruption`): closes this connection, sets the damaged file aside
    /// by the same rules as `open`, and starts a new, empty database in its place. Returns it with the path
    /// of the kept file.
    ///
    /// The new file has no apps and no devices: insert every known app again with its old ID
    /// (`insert_app` stores the ID it is given) and ask for every device ID again with `device_id`.
    /// On an error the damaged file is where it was, untouched, and the caller runs without storage.
    pub fn recover(self) -> Result<(Db, PathBuf)> {
        let path = self.path.clone();
        // Closing does not write to the file (see `open_file`).
        drop(self);
        start_over(&path, PAGE_SIZE)
    }

    /// SQLITE_CORRUPT or SQLITE_NOTADB.
    pub fn is_corruption(e: &rusqlite::Error) -> bool {
        matches!(
            e.sqlite_error_code(),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        )
    }
}

/// `oldest` is the oldest stored `t` per level, in `Level` order.
///
/// Up to 3 hours uses seconds, up to 30 days minutes, longer 5 minutes. A level that does not reach back to
/// `from` gives way to the next one, unless no coarser level holds anything older.
pub fn pick_level(from: i64, to: i64, oldest: [Option<i64>; 3]) -> Level {
    const LEVELS: [Level; 3] = [Level::S1, Level::M1, Level::M5];
    let span = to.saturating_sub(from);
    let first = match span {
        ..=10_800 => 0,
        10_801..=2_592_000 => 1,
        _ => 2,
    };
    for i in first..3 {
        let reach = oldest[i].unwrap_or(i64::MAX);
        // A coarser level starts up to one of its own steps earlier without holding older data.
        let coarser_has_more = (i + 1..3)
            .any(|j| oldest[j].is_some_and(|o| o <= reach.saturating_sub(LEVELS[j].secs())));
        if reach <= from || !coarser_has_more {
            return LEVELS[i];
        }
    }
    Level::M5
}

/// Stop below 1 GiB free, resume at 1.1 GiB or more.
pub fn disk_ok(free_bytes: u64, was_ok: bool) -> bool {
    free_bytes >= if was_ok { GIB } else { GIB + GIB / 10 }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Instant;

    use rusqlite::OpenFlags;

    use super::*;
    use crate::model::{
        DevUse, A_CPU, A_CPU_PK, A_DISK_R, A_DISK_W, A_ENERGY, A_GPU, A_MEM, A_MEM_PK, A_NET_RX,
        A_NET_TX, A_PROCS, A_VRAM, S_CPU, S_CPU_PK, S_CPU_TEMP, S_DISK_R, S_DISK_W, S_E_CPU,
        S_E_GPU, S_E_LOSS, S_MEM, S_POWER_PK,
    };
    use crate::sensors::split::{costs, Part, Power, Set};
    use crate::sensors::Out;

    /// A folder under the system temp folder, removed when dropped.
    struct Temp(PathBuf);

    thread_local! {
        /// Free disk space to report on this thread in place of the real figure.
        pub(super) static FREE: Cell<Option<u64>> = const { Cell::new(None) };
    }

    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir()
                .join(format!("taskcontrol-test-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join(FILE)
        }

        fn open(&self) -> (Db, OpenOutcome) {
            let (db, outcome) = open(&self.0).unwrap();
            (db.unwrap(), outcome)
        }

        /// Main files that were set aside; each can have a `-wal` and `-shm` beside it.
        fn damaged(&self) -> Vec<PathBuf> {
            let mut v: Vec<PathBuf> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    let name = p.to_string_lossy();
                    name.contains("damaged") && name.ends_with(".db")
                })
                .collect();
            v.sort();
            v
        }

        /// What a crash would leave: the database and its log as they are on disk now, copied while the
        /// connection is open and without any clean close.
        fn crash(&self, name: &str) -> Temp {
            let copy = Temp::new(name);
            for f in [FILE.to_owned(), format!("{FILE}-wal")] {
                if self.0.join(&f).exists() {
                    fs::copy(self.0.join(&f), copy.0.join(&f)).unwrap();
                }
            }
            copy
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(id: u32, fields: &[(usize, u64)]) -> Entry {
        let mut e = Entry {
            id,
            ..Entry::default()
        };
        for &(i, v) in fields {
            e.v[i] = v;
            e.mask |= 1 << i;
        }
        e
    }

    fn s1(t: i64, cpu: u64) -> Row {
        let mut r = Row {
            t,
            dev: pack::encode(&[], true),
            apps: pack::encode(&[], t % 60 == 0),
            ..Row::default()
        };
        r.sys.n = 1;
        r.sys.v[S_CPU] = Some(cpu);
        r
    }

    fn write(db: &mut Db, written: &mut BTreeSet<i64>, range: std::ops::Range<i64>) {
        let rows: Vec<Row> = range.map(|t| s1(t, 100)).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        written.extend(rows.iter().map(|r| r.t));
    }

    fn one<T: rusqlite::types::FromSql>(db: &Db, sql: &str) -> T {
        db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn n_of(db: &Db, level: Level, t: i64) -> i64 {
        let sql = format!("SELECT n FROM {} WHERE t=?1", level.table());
        db.conn
            .query_row(&sql, [t], |r| r.get(0))
            .optional()
            .unwrap()
            .unwrap_or(0)
    }

    /// The rule that must hold after every step, whatever the clock did: each second that was written is
    /// still in `s1`, or its minute is in `m1` covering at least as many seconds as were written, or its
    /// 5-minute bucket is in `m5` likewise.
    fn assert_no_loss(db: &Db, written: &BTreeSet<i64>) {
        for &t in written {
            let in_bucket = |step: i64| {
                let start = floor(t, step);
                written.range(start..start + step).count() as i64
            };
            let kept = one::<i64>(db, &format!("SELECT count(*) FROM s1 WHERE t={t}")) == 1
                || n_of(db, Level::M1, floor(t, 60)) >= in_bucket(60)
                || n_of(db, Level::M5, floor(t, 300)) >= in_bucket(300);
            assert!(kept, "second {t} is in no level");
        }
    }

    const DAY: i64 = 86_400;
    /// 2026-12-26 00:00:00 UTC, on a 5-minute boundary.
    const T0: i64 = 1_798_243_200;

    #[test]
    fn pick_level_follows_span_and_coverage() {
        let all = [Some(0), Some(0), Some(0)];
        assert_eq!(pick_level(100_000, 110_800, all), Level::S1);
        assert_eq!(pick_level(100_000, 110_801, all), Level::M1);
        assert_eq!(pick_level(0, 2_592_000, all), Level::M1);
        assert_eq!(pick_level(0, 2_592_001, all), Level::M5);
        // S1 starts after `from` and M1 holds older data.
        assert_eq!(
            pick_level(5000, 5300, [Some(5100), Some(600), Some(600)]),
            Level::M1
        );
        assert_eq!(pick_level(5000, 5300, [None, None, None]), Level::S1);
        // A new database: no level reaches `from`, and the coarser ones hold nothing older than S1.
        assert_eq!(
            pick_level(0, 10_800, [Some(10_130), Some(10_080), Some(9900)]),
            Level::S1
        );
        assert_eq!(
            pick_level(0, 10_800, [None, Some(5000), Some(4800)]),
            Level::M1
        );
    }

    #[test]
    fn disk_ok_has_two_limits() {
        assert!(disk_ok(2 * GIB, true));
        assert!(!disk_ok(GIB - 1, true));
        assert!(!disk_ok(GIB + GIB / 20, false));
        assert!(disk_ok(GIB + GIB / 10, false));
    }

    #[test]
    fn rolls_seconds_into_minutes() {
        let tmp = Temp::new("roll");
        let (mut db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Created);
        let rows: Vec<Row> = (6000..6180).map(|t| s1(t, t as u64 % 100)).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        db.roll_and_prune(6200).unwrap();
        let m1 = db.rows(Level::M1, 6000, 6180, 3).unwrap();
        let got: Vec<_> = m1.iter().map(|r| (r.t, r.sys.n, r.sys.v[S_CPU])).collect();
        // Means of t mod 100: 29.5, 56.17 and 49.5.
        assert_eq!(
            got,
            [
                (6000, 60, Some(30)),
                (6060, 60, Some(56)),
                (6120, 60, Some(50))
            ]
        );
        assert_eq!(m1[1].sys.v[S_CPU_PK], Some(99));
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 180);
        // The 5-minute bucket 6000..6300 has not ended.
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM m5"), 0);
        db.roll_and_prune(6400).unwrap();
        assert_eq!(n_of(&db, Level::M5, 6000), 180);
        assert_eq!(
            db.bounds().unwrap(),
            [Some((6000, 6179)), Some((6000, 6120)), Some((6000, 6000))]
        );
    }

    #[test]
    fn deletes_only_after_the_rollup_is_committed() {
        let tmp = Temp::new("prune");
        let (mut db, _) = tmp.open();
        let old = T0 - 4 * DAY;
        let mut written = BTreeSet::new();
        write(&mut db, &mut written, old..old + 10);
        db.roll_and_prune(T0).unwrap();
        assert_eq!(n_of(&db, Level::M1, old), 10);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 0);
        assert_no_loss(&db, &written);

        // The rollup fails: nothing is deleted.
        let tmp = Temp::new("prune-fail");
        let (mut db, _) = tmp.open();
        write(&mut db, &mut written, old..old + 10);
        db.conn.execute_batch("DROP TABLE m1").unwrap();
        assert!(db.roll_and_prune(T0).is_err());
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 10);
    }

    #[test]
    fn how_long_is_kept_is_understood_or_nothing_goes() {
        assert_eq!(keep_seconds("1d"), Some(DAY));
        assert_eq!(keep_seconds("12m"), Some(31_557_600));
        for text in ["", "d", "0d", "-3d", "30", "1000m", "3y", "3 d"] {
            assert_eq!(keep_seconds(text), None, "{text}");
        }
    }

    /// Ten days of all kinds of rows, and a bystander.
    fn ten_days(tmp: &Temp) -> Db {
        let (mut db, _) = tmp.open();
        let today = T0.div_euclid(DAY);
        for ago in 0..10 {
            let t = (today - ago) * DAY + 600;
            for level in [Level::S1, Level::M1, Level::M5] {
                db.write_rows(level, &[s1(t, 5)]).unwrap();
            }
            let day = today - ago;
            db.conn()
                .execute_batch(&format!(
                    "INSERT INTO space VALUES(1,{t},2,3);
                     INSERT INTO app_day(app,day,secs,cpu,rx,tx,rd,wr,energy)
                     VALUES(1,{day},1,1,1,1,1,1,1);
                     INSERT INTO event(t,until,kind,key,subject,detail,n,read)
                     VALUES({t},1,1,'','','',1,0);"
                ))
                .unwrap();
        }
        db
    }

    fn left(db: &Db, table: &str) -> i64 {
        one(db, &format!("SELECT count(*) FROM {table}"))
    }

    #[test]
    fn what_is_older_than_chosen_goes_at_once() {
        let tmp = Temp::new("keep");
        let mut db = ten_days(&tmp);
        // Nothing is chosen, or nothing that is understood: all stays.
        delete_old(db.conn(), T0).unwrap();
        db.set_setting(KEEP, "soon").unwrap();
        delete_old(db.conn(), T0).unwrap();
        assert_eq!(left(&db, "m5"), 10);
        // Three whole days, and the one that has begun.
        db.set_setting(KEEP, "3d").unwrap();
        delete_old(db.conn(), T0).unwrap();
        for table in ["s1", "m1", "m5", "space", "app_day"] {
            assert_eq!(left(&db, table), 4, "{table}");
        }
        assert_eq!(left(&db, "event"), 10);
        assert_eq!(db.get_setting(KEEP).unwrap().as_deref(), Some("3d"));
    }

    #[test]
    fn what_gets_older_than_chosen_goes_day_by_day() {
        let tmp = Temp::new("keep-days");
        let mut db = ten_days(&tmp);
        // Without the choice the coarsest rows stay for good.
        for _ in 0..20 {
            db.roll_and_prune(T0).unwrap();
        }
        assert_eq!((left(&db, "m5"), left(&db, "space")), (10, 10));
        db.set_setting(KEEP, "3d").unwrap();
        // One day a call, so that a wrong clock cannot take all of it.
        db.roll_and_prune(T0).unwrap();
        assert_eq!((left(&db, "m5"), left(&db, "space")), (9, 9));
        for _ in 0..20 {
            db.roll_and_prune(T0).unwrap();
        }
        for table in ["m5", "space", "app_day"] {
            assert_eq!(left(&db, table), 4, "{table}");
        }
        assert_eq!(left(&db, "event"), 10);
    }

    #[test]
    fn clock_back_overwrites_and_rolls_again() {
        let tmp = Temp::new("clock-back");
        let (mut db, _) = tmp.open();
        let rows: Vec<Row> = (1000..1060).map(|t| s1(t, 100)).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        db.roll_and_prune(1100).unwrap();
        assert_eq!(meta_int(&db.conn, "m1_done").unwrap(), Some(1080));

        db.write_rows(Level::S1, &[s1(1030, 9999)]).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT cpu FROM s1 WHERE t=1030"), 9999);
        assert_eq!(meta_int(&db.conn, "m1_done").unwrap(), Some(1020));
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 60);

        db.roll_and_prune(1100).unwrap();
        let m1 = db.moment(Level::M1, 1030).unwrap().unwrap().0;
        assert_eq!((m1.t, m1.sys.n), (1020, 40));
        assert_eq!(m1.sys.v[S_CPU], Some((39 * 100 + 9999 + 20) / 40));
        assert_eq!(m1.sys.v[S_CPU_PK], Some(9999));
    }

    /// Rows of a minute that arrive after the minute was rolled up, as happens every minute when the writer
    /// still holds the last seconds in its buffer.
    #[test]
    fn late_rows_are_rolled_before_they_can_be_deleted() {
        let tmp = Temp::new("late");
        let (mut db, _) = tmp.open();
        let mut written = BTreeSet::new();
        write(&mut db, &mut written, T0..T0 + 56);
        db.roll_and_prune(T0 + 65).unwrap();
        assert_eq!(n_of(&db, Level::M1, T0), 56);

        write(&mut db, &mut written, T0 + 56..T0 + 60);
        assert_eq!(meta_int(&db.conn, "m1_done").unwrap(), Some(T0));
        // A crash now, then only the deleting step, far in the future: the minute is not touched.
        let crashed = tmp.crash("late-crash");
        let (mut after, outcome) = crashed.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        after.prune(T0 + 10 * DAY).unwrap();
        assert_eq!(one::<i64>(&after, "SELECT count(*) FROM s1"), 60);

        db.roll_and_prune(T0 + 10 * DAY).unwrap();
        assert_eq!(n_of(&db, Level::M1, T0), 60);
        assert_eq!(n_of(&db, Level::M5, T0), 60);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 0);
        assert_no_loss(&db, &written);
    }

    #[test]
    fn clock_years_ahead_then_corrected() {
        let tmp = Temp::new("clock-ahead");
        let (mut db, _) = tmp.open();
        let mut written = BTreeSet::new();
        write(&mut db, &mut written, T0..T0 + 7200);
        for now in [T0 + 3600, T0 + 7200] {
            db.roll_and_prune(now).unwrap();
        }
        // The clock jumps 5 years ahead and stays there for 10 minutes.
        let far = T0 + 5 * 365 * DAY;
        for minute in 0..10 {
            let at = far + minute * 60;
            write(&mut db, &mut written, at..at + 60);
            db.roll_and_prune(at + 60).unwrap();
            assert_no_loss(&db, &written);
        }
        // Everything recorded so far looked old to that clock, and all of it is still held by a rollup.
        assert_eq!(
            one::<i64>(&db, &format!("SELECT sum(n) FROM m5 WHERE t<{far}")),
            7200
        );

        // The clock is corrected. New rows are far below the marks that the wrong clock left behind.
        write(&mut db, &mut written, T0 + 7200..T0 + 7500);
        assert_eq!(meta_int(&db.conn, "m1_done").unwrap(), Some(T0 + 7200));
        for now in [T0 + 7505, T0 + 7800, T0 + 4 * DAY, T0 + 40 * DAY] {
            db.roll_and_prune(now).unwrap();
            assert_no_loss(&db, &written);
        }
        assert_eq!(n_of(&db, Level::M5, T0 + 7200), 300);
        // The rows from the wrong clock are ahead of the real clock and are kept.
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 600);
    }

    /// Like the one above, but every stored second is gone when the clock is corrected, so the new rows are
    /// not older than any stored row. Only the comparison with the mark catches this.
    #[test]
    fn clock_corrected_with_no_seconds_left() {
        let tmp = Temp::new("clock-empty");
        let (mut db, _) = tmp.open();
        let mut written = BTreeSet::new();
        let far = T0 + 5 * 365 * DAY;
        write(&mut db, &mut written, far..far + 60);
        db.roll_and_prune(far + 70).unwrap();
        db.roll_and_prune(far + 10 * DAY).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 0);

        write(&mut db, &mut written, T0..T0 + 60);
        db.prune(T0 + 10 * DAY).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 60);
        db.roll_and_prune(T0 + 10 * DAY).unwrap();
        assert_eq!(n_of(&db, Level::M1, T0), 60);
        assert_no_loss(&db, &written);
    }

    #[test]
    fn clock_set_back_a_year_then_corrected() {
        let tmp = Temp::new("clock-year");
        let (mut db, _) = tmp.open();
        let mut written = BTreeSet::new();
        // A year ago this PC recorded 10 minutes. Seconds and minutes of it are long gone.
        let past = T0 - 365 * DAY;
        write(&mut db, &mut written, past..past + 600);
        db.roll_and_prune(past + 700).unwrap();
        db.roll_and_prune(past + 40 * DAY).unwrap();
        db.roll_and_prune(past + 41 * DAY).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 0);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM m1"), 0);
        assert_eq!(n_of(&db, Level::M5, past), 300);

        write(&mut db, &mut written, T0..T0 + 600);
        db.roll_and_prune(T0 + 610).unwrap();
        // The clock goes back a year for 90 seconds, onto the old bucket.
        write(&mut db, &mut written, past + 30..past + 120);
        assert_eq!(meta_int(&db.conn, "m5_done").unwrap(), Some(past));
        db.roll_and_prune(past + 125).unwrap();
        assert_no_loss(&db, &written);
        // Nothing was deleted, and the old bucket was not replaced by one that covers less.
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 690);
        assert_eq!(n_of(&db, Level::M1, past + 60), 60);
        assert_eq!(n_of(&db, Level::M5, past), 300);

        // Corrected again.
        write(&mut db, &mut written, T0 + 600..T0 + 900);
        for now in [T0 + 905, T0 + 5 * DAY, T0 + 45 * DAY] {
            db.roll_and_prune(now).unwrap();
            assert_no_loss(&db, &written);
        }
        assert_eq!(n_of(&db, Level::M5, T0 + 600), 300);
        assert_eq!(n_of(&db, Level::M5, past), 300);
    }

    #[test]
    fn crash_between_any_two_steps_loses_nothing() {
        let tmp = Temp::new("crash");
        let (mut db, _) = tmp.open();
        let old = T0 - 4 * DAY;
        let mut written = BTreeSet::new();
        write(&mut db, &mut written, old..old + 300);

        // After the write.
        let a = tmp.crash("crash-a");
        let (mut db_a, outcome) = a.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(one::<i64>(&db_a, "SELECT count(*) FROM s1"), 300);

        // After the rollup is committed, before anything is deleted.
        db_a.roll(T0).unwrap();
        let b = a.crash("crash-b");
        let (mut db_b, _) = b.open();
        assert_eq!(one::<i64>(&db_b, "SELECT count(*) FROM s1"), 300);
        assert_eq!(n_of(&db_b, Level::M5, old), 300);
        assert_no_loss(&db_b, &written);

        // After the delete.
        db_b.roll_and_prune(T0).unwrap();
        let c = b.crash("crash-c");
        let (db_c, _) = c.open();
        assert_eq!(one::<i64>(&db_c, "SELECT count(*) FROM s1"), 0);
        assert_eq!(one::<i64>(&db_c, "SELECT sum(n) FROM m1"), 300);
        assert_no_loss(&db_c, &written);
        assert!(a.damaged().is_empty() && b.damaged().is_empty() && c.damaged().is_empty());
    }

    /// After a rollup's source rows are gone, rolling the bucket again from what little arrives later must
    /// not replace it.
    #[test]
    fn a_rollup_is_not_replaced_by_one_that_covers_less() {
        let tmp = Temp::new("keep-larger");
        let (mut db, _) = tmp.open();
        let old = T0 - 4 * DAY;
        let rows: Vec<Row> = (old..old + 60).map(|t| s1(t, 500)).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        db.roll_and_prune(T0).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 0);

        db.write_rows(Level::S1, &[s1(old + 7, 9000)]).unwrap();
        db.roll_and_prune(T0).unwrap();
        let m1 = db.moment(Level::M1, old).unwrap().unwrap().0;
        assert_eq!((m1.sys.n, m1.sys.v[S_CPU]), (60, Some(500)));
    }

    #[test]
    fn a_row_that_cannot_be_decoded_stops_nothing() {
        let tmp = Temp::new("bad-row");
        let (mut db, _) = tmp.open();
        let mut rows: Vec<Row> = (T0..T0 + 60).map(|t| s1(t, 200)).collect();
        rows[0].apps = pack::encode(&[entry(7, &[(A_MEM, 900), (A_PROCS, 1)])], true);
        rows[10].apps = vec![0xEE; 40];
        rows[10].dev = Vec::new();
        db.write_rows(Level::S1, &rows).unwrap();
        // Values of the wrong type, as a damaged page could hold.
        db.conn
            .execute(
                "UPDATE s1 SET cpu=x'00', mem='x', apps=7 WHERE t=?1",
                [T0 + 20],
            )
            .unwrap();

        let (row, entries) = db.moment(Level::S1, T0 + 10).unwrap().unwrap();
        assert_eq!((row.sys.v[S_CPU], entries.len()), (Some(200), 0));
        let (row, entries) = db.moment(Level::S1, T0 + 20).unwrap().unwrap();
        assert_eq!(
            (row.sys.v[S_CPU], row.sys.v[S_MEM], entries.len()),
            (None, None, 0)
        );
        assert_eq!(
            db.moment(Level::S1, T0 + 30).unwrap().unwrap().1[0].v[A_MEM],
            900
        );
        assert_eq!(db.rows(Level::S1, T0, T0 + 60, 0).unwrap().len(), 60);
        let pts = db
            .graph(Level::S1, T0, T0 + 60, 60, Measure::Cpu, None)
            .unwrap();
        assert_eq!(pts.len(), 59);

        db.roll_and_prune(T0 + 4 * DAY).unwrap();
        let (m1, apps) = db.moment(Level::M1, T0).unwrap().unwrap();
        // All 60 seconds are counted; the unknown CPU value is left out of the average.
        assert_eq!((m1.sys.n, m1.sys.v[S_CPU]), (60, Some(200)));
        // The app is counted for the 58 rows whose list could be read.
        assert_eq!(apps[0].v[A_MEM], 870);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 0);
    }

    #[test]
    fn damaged_file_is_renamed_and_kept() {
        let tmp = Temp::new("damaged");
        fs::write(tmp.file(), [0xFFu8; 4096]).unwrap();
        let (mut db, outcome) = tmp.open();
        let OpenOutcome::Recovered { kept } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(fs::read(&kept).unwrap(), [0xFFu8; 4096]);
        assert_eq!(
            db.get_setting("recovered_from").unwrap(),
            Some(kept.to_string_lossy().into_owned())
        );
        db.write_rows(Level::S1, &[s1(5, 1)]).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 1);
        db.close_clean();

        // A second damaged file, most likely within the same second: the first one is not replaced.
        fs::write(tmp.file(), [0xEEu8; 5000]).unwrap();
        let (_db, outcome) = tmp.open();
        let OpenOutcome::Recovered { kept: second } = outcome else {
            panic!("{outcome:?}");
        };
        assert_ne!(kept, second);
        assert_eq!(fs::read(&kept).unwrap(), [0xFFu8; 4096]);
        assert_eq!(fs::read(&second).unwrap(), [0xEEu8; 5000]);
    }

    #[test]
    fn set_aside_never_takes_a_name_in_use() {
        let tmp = Temp::new("aside");
        let taken = tmp.0.join("history.damaged-20261226-101500.db");
        fs::write(&taken, b"first").unwrap();
        // A log file alone also makes a name unusable.
        fs::write(
            tmp.0.join("history.damaged-20261226-101500-2.db-wal"),
            b"log",
        )
        .unwrap();
        fs::write(tmp.file(), b"second").unwrap();
        fs::write(tmp.0.join("history.db-wal"), b"second log").unwrap();

        let kept = set_aside(&tmp.file(), "20261226-101500").unwrap();
        assert_eq!(kept, tmp.0.join("history.damaged-20261226-101500-3.db"));
        assert_eq!(fs::read(&taken).unwrap(), b"first");
        assert_eq!(fs::read(&kept).unwrap(), b"second");
        assert_eq!(
            fs::read(tmp.0.join("history.damaged-20261226-101500-3.db-wal")).unwrap(),
            b"second log"
        );
        assert!(!tmp.file().exists() && !tmp.0.join("history.db-wal").exists());
    }

    #[test]
    fn stamp_is_a_utc_date() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_709_164_800 + 86_399), "20240229-235959");
        assert_eq!(stamp(T0 as u64 + 3661), "20261226-010101");
    }

    /// The damaged file cannot be renamed: it is left exactly as it is and no new database is started.
    #[test]
    fn damaged_file_that_cannot_be_renamed_is_left_alone() {
        let tmp = Temp::new("no-rename");
        fs::write(tmp.file(), [0xFFu8; 4096]).unwrap();
        fs::write(tmp.0.join("history.db-wal"), b"log").unwrap();
        // Shared for reading and writing but not for deleting, which is what a rename needs.
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(tmp.file())
            .unwrap();
        assert!(open(&tmp.0).is_err());
        drop(hold);
        assert_eq!(fs::read(tmp.file()).unwrap(), [0xFFu8; 4096]);
        assert_eq!(fs::read(tmp.0.join("history.db-wal")).unwrap(), b"log");
        assert!(tmp.damaged().is_empty());
    }

    #[test]
    fn a_locked_database_is_not_damage() {
        let tmp = Temp::new("locked");
        let (mut db, _) = tmp.open();
        db.write_rows(Level::S1, &[s1(5, 1)]).unwrap();
        db.close_clean();
        let before = fs::read(tmp.file()).unwrap();

        // Another program holds the file with no sharing at all.
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(tmp.file())
            .unwrap();
        let err = open(&tmp.0).err().unwrap();
        assert!(!Db::is_corruption(&err));
        drop(hold);
        assert!(tmp.damaged().is_empty());
        assert_eq!(fs::read(tmp.file()).unwrap(), before);

        // Another connection is in the middle of a write.
        let other = Connection::open(tmp.file()).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let err = open(&tmp.0).err().unwrap();
        assert_eq!(err.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        drop(other);
        assert!(tmp.damaged().is_empty());

        let (db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 1);
    }

    #[test]
    fn newer_file_is_not_touched() {
        let tmp = Temp::new("too-new");
        tmp.open().0.close_clean();
        Connection::open(tmp.file())
            .unwrap()
            .execute_batch("PRAGMA user_version=99")
            .unwrap();
        let before = fs::read(tmp.file()).unwrap();
        let (db, outcome) = open(&tmp.0).unwrap();
        assert!(db.is_none());
        assert_eq!(outcome, OpenOutcome::TooNew(99));
        assert_eq!(fs::read(tmp.file()).unwrap(), before);
    }

    #[test]
    fn a_file_of_another_program_is_kept() {
        let tmp = Temp::new("foreign");
        let other = Connection::open(tmp.file()).unwrap();
        other
            .execute_batch("CREATE TABLE notes(x); INSERT INTO notes VALUES('mine')")
            .unwrap();
        drop(other);
        let before = fs::read(tmp.file()).unwrap();
        let (_db, outcome) = tmp.open();
        let OpenOutcome::Recovered { kept } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(fs::read(kept).unwrap(), before);
    }

    #[test]
    fn unclean_stop_is_checked_and_opened() {
        let tmp = Temp::new("unclean");
        let (mut db, _) = tmp.open();
        db.write_rows(Level::S1, &[s1(5, 1)]).unwrap();
        assert_eq!(db.get_setting("clean").unwrap().as_deref(), Some("0"));
        drop(db);
        let (db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 1);
        db.close_clean();
        let conn = Connection::open(tmp.file()).unwrap();
        assert_eq!(meta_int(&conn, "clean").unwrap(), Some(1));
        // The log was emptied into the database file.
        let wal = tmp.0.join("history.db-wal");
        assert!(!wal.exists() || fs::metadata(wal).unwrap().len() == 0);
    }

    #[test]
    fn moment_fills_in_unchanged_values() {
        let tmp = Temp::new("moment");
        let (mut db, _) = tmp.open();
        let first = entry(
            7,
            &[(A_CPU, 100), (A_MEM, 1000), (A_PROCS, 1), (A_DISK_R, 10)],
        );
        let mut rows = vec![s1(600, 0), s1(601, 0), s1(602, 0)];
        rows[0].apps = pack::encode(&[first], true);
        rows[1].apps = pack::encode(&[entry(7, &[(A_CPU, 300)])], false);
        db.write_rows(Level::S1, &rows).unwrap();
        let (row, apps) = db.moment(Level::S1, 602).unwrap().unwrap();
        assert_eq!(row.t, 602);
        assert_eq!(
            (apps[0].id, apps[0].v[A_MEM], apps[0].v[A_CPU]),
            (7, 1000, 0)
        );
        assert_eq!(db.moment(Level::S1, 603).unwrap(), None);
        assert_eq!(db.moment(Level::M1, 602).unwrap(), None);
    }

    #[test]
    fn bounds_of_what_has_a_value() {
        let tmp = Temp::new("bounds-of");
        let (mut db, _) = tmp.open();
        let none = [None; 3];
        assert_eq!(db.bounds_of(Measure::Cpu, None).unwrap(), none);
        // The CPU from 0 on, watts from 600, a disk from 900 and its temperature from 1200.
        let make = |t: i64| {
            let mut r = s1(t, 100);
            r.sys.v[S_E_CPU] = (t >= 600).then_some(400);
            let mut dev = Vec::new();
            if t >= 900 {
                dev.push(entry(3, &[(D_DISK_R, 1)]));
            }
            if t >= 1200 {
                dev[0] = entry(3, &[(D_DISK_R, 1), (D_TEMP, 380)]);
            }
            r.dev = pack::encode(&dev, true);
            r
        };
        for (level, from) in [(Level::M5, 0), (Level::M1, 0), (Level::S1, 1000)] {
            let rows: Vec<Row> = (from..1500)
                .step_by(level.secs() as usize)
                .map(make)
                .collect();
            db.write_rows(level, &rows).unwrap();
        }
        let first = |m, dev| db.bounds_of(m, dev).unwrap().map(|b| b.map(|b| b.0));
        let all = |s1, m1, m5| [Some(s1), Some(m1), Some(m5)];
        assert_eq!(first(Measure::Cpu, None), all(1000, 0, 0));
        assert_eq!(first(Measure::Power, None), all(1000, 600, 600));
        assert_eq!(first(Measure::Disk, Some(3)), all(1000, 900, 900));
        assert_eq!(first(Measure::Temp, Some(3)), all(1200, 1200, 1200));
        assert_eq!(first(Measure::Temp, None), [None; 3]);
        assert_eq!(first(Measure::Disk, Some(4)), [None; 3]);
        assert_eq!(
            db.bounds_of(Measure::Cpu, None).unwrap()[2],
            Some((0, 1200))
        );
    }

    /// Run with: `cargo test --release --lib bench_all_time -- --ignored --nocapture`
    #[test]
    #[ignore = "speed measurement; run in a release build"]
    fn bench_all_time() {
        let tmp = Temp::new("bench-all");
        let (mut db, _) = tmp.open();
        bench_fill(&mut db, &mut Lcg(7), Level::M5, 365 * DAY, T0, true);
        let time = |name: &str, f: &mut dyn FnMut() -> usize| {
            let mut best = f64::MAX;
            for _ in 0..3 {
                let at = Instant::now();
                f();
                best = best.min(at.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{name}: {best:.1} ms");
        };
        let from = T0 - 365 * DAY;
        // 8 hours of each day are left out.
        let parts: Vec<_> = (0..365)
            .map(|d| (from + d * DAY, from + d * DAY + 57_600, 3))
            .collect();
        for (name, m, dev) in [
            ("CPU", Measure::Cpu, None),
            ("power", Measure::Power, None),
            ("one disk", Measure::Disk, Some(1)),
            ("a device that never was", Measure::Disk, Some(99)),
        ] {
            time(&format!("first value, {name}"), &mut || {
                db.bounds_of(m, dev).unwrap().len()
            });
            time(&format!("graph, {name}"), &mut || {
                db.graph(Level::M5, from, T0, 700, m, dev).unwrap().len()
            });
            time(&format!("graph in 365 parts, {name}"), &mut || {
                db.graph_parts(Level::M5, &parts, m, dev).unwrap().len()
            });
        }
    }

    #[test]
    fn graph_leaves_gaps_empty() {
        let tmp = Temp::new("graph");
        let (mut db, _) = tmp.open();
        let mut rows: Vec<Row> = (0..10)
            .chain(20..30)
            .map(|t| s1(t, t as u64 * 10))
            .collect();
        rows[3].sys.v[S_DISK_R] = Some(700);
        rows[3].sys.v[S_DISK_W] = Some(300);
        db.write_rows(Level::S1, &rows).unwrap();
        let pts = db.graph(Level::S1, 0, 30, 30, Measure::Cpu, None).unwrap();
        let ts: Vec<i64> = pts.iter().map(|p| p.t).collect();
        assert_eq!(ts, (0..10).chain(20..30).collect::<Vec<i64>>());
        assert_eq!(
            pts[12],
            Pt {
                t: 22,
                avg: 220.0,
                peak: 220.0,
                n: 1
            }
        );

        // Three buckets of 10 seconds: the middle one has no point.
        let pts = db.graph(Level::S1, 0, 30, 3, Measure::Cpu, None).unwrap();
        assert_eq!(pts.len(), 2);
        assert_eq!(
            pts[0],
            Pt {
                t: 0,
                avg: 45.0,
                peak: 90.0,
                n: 10
            }
        );
        assert_eq!(pts[1].t, 20);
        // Unknown disk values give no point; the one known second gives its rate.
        let pts = db.graph(Level::S1, 0, 30, 3, Measure::Disk, None).unwrap();
        assert_eq!(
            pts,
            [Pt {
                t: 3,
                avg: 1000.0,
                peak: 1000.0,
                n: 1
            }]
        );
        // More buckets than seconds, an empty range and no buckets.
        assert_eq!(
            db.graph(Level::S1, 0, 30, 5000, Measure::Cpu, None)
                .unwrap()
                .len(),
            20
        );
        assert!(db
            .graph(Level::S1, 30, 0, 10, Measure::Cpu, None)
            .unwrap()
            .is_empty());
        assert!(db
            .graph(Level::S1, 0, 30, 0, Measure::Cpu, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn graph_of_minutes_weights_by_seconds_and_keeps_peaks() {
        let tmp = Temp::new("graph-m1");
        let (mut db, _) = tmp.open();
        let mut rows = vec![s1(600, 1000), s1(660, 4000)];
        rows[0].sys.n = 60;
        rows[0].sys.v[S_CPU_PK] = Some(5000);
        rows[0].sys.v[S_DISK_R] = Some(6000);
        rows[0].sys.v[S_DISK_W] = Some(0);
        rows[0].sys.v[crate::model::S_DISK_PK] = Some(900);
        rows[1].sys.n = 30;
        rows[1].sys.v[S_CPU_PK] = Some(4500);
        rows[1].sys.v[S_DISK_R] = Some(3000);
        rows[1].sys.v[S_DISK_W] = Some(0);
        db.write_rows(Level::M1, &rows).unwrap();
        let pts = db
            .graph(Level::M1, 600, 900, 1, Measure::Cpu, None)
            .unwrap();
        assert_eq!(
            pts,
            [Pt {
                t: 600,
                avg: 2000.0,
                peak: 5000.0,
                n: 90
            }]
        );
        let pts = db
            .graph(Level::M1, 600, 900, 1, Measure::Disk, None)
            .unwrap();
        assert_eq!(
            pts,
            [Pt {
                t: 600,
                avg: 100.0,
                peak: 900.0,
                n: 90
            }]
        );
    }

    #[test]
    fn graph_tells_sent_and_received_apart() {
        let tmp = Temp::new("graph-ways");
        let (mut db, _) = tmp.open();
        let mut rows = vec![s1(600, 1000), s1(660, 1000), s1(720, 1000)];
        for (row, (n, sent, got)) in rows.iter_mut().zip([
            (60, Some(6000), Some(600)),
            (30, Some(300), Some(0)),
            (60, None, Some(60)),
        ]) {
            row.sys.n = n;
            row.sys.v[crate::model::S_NET_TX] = sent;
            row.sys.v[crate::model::S_NET_RX] = got;
        }
        db.write_rows(Level::M1, &rows).unwrap();
        let point = |avg: f64, peak: f64, n: u32| Pt {
            t: 600,
            avg,
            peak,
            n,
        };
        let [up, down] = db.graph_ways(Level::M1, &[(600, 900, 1)]).unwrap();
        assert_eq!(up, [point(70.0, 100.0, 90)]);
        assert_eq!(down, [point(4.4, 10.0, 150)]);
        // In parts, as the graph leaves out long stretches without data.
        let parts = [(600, 660, 5), (660, 720, 5), (900, 600, 5)];
        let [up, down] = db.graph_ways(Level::M1, &parts).unwrap();
        let sum = db
            .graph_parts(Level::M1, &parts, Measure::Net, None)
            .unwrap();
        assert_eq!((up.len(), down.len(), sum.len()), (2, 2, 2));
        for ((a, b), p) in up.iter().zip(&down).zip(&sum) {
            assert_eq!((a.t, a.n, a.avg + b.avg), (p.t, p.n, p.avg));
        }
    }

    #[test]
    fn graph_of_one_device() {
        let tmp = Temp::new("graph-dev");
        let (mut db, _) = tmp.open();
        let disk = db.device_id(0, "disk0", "Disk 0").unwrap();
        let gpu = db.device_id(1, "gpu0", "GPU").unwrap();
        assert_ne!(disk, gpu);
        assert_eq!(db.device_id(0, "disk0", "Disk 0 (C:)").unwrap(), disk);
        assert_eq!(
            one::<String>(&db, "SELECT name FROM device WHERE key='disk0'"),
            "Disk 0 (C:)"
        );

        let mut rows: Vec<Row> = (0..4).map(|t| s1(t, 0)).collect();
        for (i, r) in rows.iter_mut().enumerate().take(3) {
            let v = i as u64 + 1;
            r.dev = pack::encode(
                &[
                    entry(disk, &[(D_DISK_R, 100 * v), (D_DISK_W, 50)]),
                    entry(gpu, &[(D_GPU, 1000 * v)]),
                ],
                true,
            );
        }
        db.write_rows(Level::S1, &rows).unwrap();
        let pts = db
            .graph(Level::S1, 0, 4, 2, Measure::Disk, Some(disk))
            .unwrap();
        assert_eq!(
            pts,
            [
                Pt {
                    t: 0,
                    avg: 200.0,
                    peak: 250.0,
                    n: 2
                },
                Pt {
                    t: 2,
                    avg: 350.0,
                    peak: 350.0,
                    n: 1
                }
            ]
        );
        let pts = db
            .graph(Level::S1, 0, 4, 1, Measure::Gpu, Some(gpu))
            .unwrap();
        assert_eq!(
            pts,
            [Pt {
                t: 0,
                avg: 2000.0,
                peak: 3000.0,
                n: 3
            }]
        );
        assert!(db
            .graph(Level::S1, 0, 4, 1, Measure::Gpu, Some(99))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn rows_are_sampled_evenly_on_coarse_levels() {
        let tmp = Temp::new("rows");
        let (mut db, _) = tmp.open();
        let mut rows: Vec<Row> = (0..100).map(|i| s1(i * 60, i as u64)).collect();
        rows.iter_mut().for_each(|r| r.sys.n = 60);
        db.write_rows(Level::M1, &rows).unwrap();
        let got = db.rows(Level::M1, 0, 6000, 10).unwrap();
        let ts: Vec<i64> = got.iter().map(|r| r.t).collect();
        assert_eq!(ts, (0..10).map(|i| i * 600).collect::<Vec<i64>>());
        assert_eq!(got[3], rows[30]);
        // Fewer rows than asked for: each one once.
        assert_eq!(db.rows(Level::M1, 0, 600, 120).unwrap().len(), 10);
        assert!(db.rows(Level::M1, 0, 6000, 0).unwrap().is_empty());
    }

    #[test]
    fn apps_and_settings() {
        let tmp = Temp::new("apps");
        let (mut db, _) = tmp.open();
        db.insert_app(1, r"C:\a.exe", 10).unwrap();
        db.insert_app(2, r"C:\b.exe", 11).unwrap();
        // The same app again, as after a recovery, changes nothing.
        db.insert_app(1, r"C:\a.exe", 99).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT first_seen FROM app WHERE id=1"), 10);
        // IDs are the caller's: gaps and order are kept, as when a registry is stored again after recovery.
        db.insert_app(40, r"C:\z.exe", 12).unwrap();
        assert_eq!(db.load_apps().unwrap().pop().unwrap().0, 40);
        db.conn.execute("DELETE FROM app WHERE id=40", []).unwrap();
        // An ID or a path stored with a different partner is refused.
        assert!(db.insert_app(1, r"C:\other.exe", 12).is_err());
        assert!(db.insert_app(3, r"c:\A.EXE", 12).is_err());
        let facts = Facts {
            name: "B".into(),
            company: "B Corp".into(),
            size: 1234,
            mtime: 77,
            sign: Sign::Valid,
            signer: "B GmbH".into(),
            sha256: Some([7; 32]),
            ..Facts::default()
        };
        db.set_facts(2, &facts).unwrap();
        db.set_last_seen(&HashMap::from([(2, 90)])).unwrap();
        let stored = db.load_facts().unwrap();
        assert_eq!((stored[0].first_seen, stored[0].stamp), (10, None));
        assert_eq!(
            stored[1],
            StoredFacts {
                id: 2,
                sign: Sign::Valid,
                signer: "B GmbH".into(),
                package: String::new(),
                first_seen: 11,
                last_seen: 90,
                stamp: Some((1234, 77)),
            }
        );
        // What is not known is stored as that, and not as an empty text or a zero.
        let null = "SELECT count(*) FROM app WHERE id=2 AND country IS NULL AND length(sha256)=32";
        assert_eq!(one::<i64>(&db, null), 1);
        assert_eq!(
            db.load_apps().unwrap(),
            [
                (1, r"C:\a.exe".to_owned(), None, None),
                (
                    2,
                    r"C:\b.exe".to_owned(),
                    Some("B".to_owned()),
                    Some("B Corp".to_owned())
                )
            ]
        );

        assert_eq!(db.get_setting("theme").unwrap(), None);
        db.set_setting("theme", "dark").unwrap();
        db.set_setting("theme", "light").unwrap();
        assert_eq!(db.get_setting("theme").unwrap().as_deref(), Some("light"));
        // A setting cannot move a rollup mark.
        assert!(db.set_setting("m1_done", "99999999999").is_err());
        assert!(db.size_bytes() > 0);
    }

    /// The file is damaged while the program runs. The writer recovers without a restart, and the apps it
    /// holds in memory go into the new file under the IDs that the live data still uses.
    #[test]
    fn recover_while_running_keeps_the_file_and_the_app_ids() {
        let tmp = Temp::new("recover");
        let (mut db, _) = tmp.open();
        let apps = [(3u32, r"C:\a.exe"), (17, r"C:\b.exe"), (9, r"C:\c.exe")];
        for (id, path) in apps {
            db.insert_app(id, path, 5).unwrap();
        }
        // More than the connection keeps in memory, so reading has to go to the file.
        let list: Vec<Entry> = (1..200).map(|id| entry(id, &[(A_MEM, 123_456)])).collect();
        let mut rows: Vec<Row> = (0..3000).map(|t| s1(t, 100)).collect();
        rows.iter_mut()
            .for_each(|r| r.apps = pack::encode(&list, true));
        db.write_rows(Level::S1, &rows).unwrap();
        db.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        // Another handle overwrites the whole file.
        let len = fs::metadata(tmp.file()).unwrap().len() as usize;
        let garbage = vec![0xA5u8; len];
        fs::OpenOptions::new()
            .write(true)
            .open(tmp.file())
            .unwrap()
            .write_all(&garbage)
            .unwrap();
        let err = db.rows(Level::S1, 0, 3000, 0).unwrap_err();
        assert!(Db::is_corruption(&err), "{err:?}");

        let (mut db, kept) = db.recover().unwrap();
        assert_eq!(fs::read(&kept).unwrap(), garbage);
        assert_eq!(tmp.damaged(), std::slice::from_ref(&kept));
        assert_eq!(
            db.get_setting("recovered_from").unwrap(),
            Some(kept.to_string_lossy().into_owned())
        );
        assert!(db.load_apps().unwrap().is_empty());
        for (id, path) in apps {
            db.insert_app(id, path, 700).unwrap();
        }
        let ids: Vec<u32> = db.load_apps().unwrap().iter().map(|a| a.0).collect();
        assert_eq!(ids, [3, 9, 17]);
        db.write_rows(Level::S1, &[s1(700, 1)]).unwrap();
        db.roll_and_prune(800).unwrap();
        assert_eq!(n_of(&db, Level::M1, 660), 1);

        // The same again, but the damaged file cannot be renamed: it stays as it is, with no new file.
        db.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        let before = fs::read(tmp.file()).unwrap();
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(tmp.file())
            .unwrap();
        assert!(db.recover().is_err());
        drop(hold);
        assert_eq!(fs::read(tmp.file()).unwrap(), before);
        assert_eq!(tmp.damaged(), [kept]);
    }

    #[test]
    fn new_file_layout() {
        let tmp = Temp::new("layout");
        let (db, _) = tmp.open();
        assert_eq!(one::<u32>(&db, "PRAGMA page_size"), PAGE_SIZE);
        assert_eq!(
            one::<u32>(&db, "PRAGMA wal_autocheckpoint") * PAGE_SIZE,
            CHECKPOINT_BYTES
        );
        assert_eq!(one::<i64>(&db, "PRAGMA cache_size"), -512);
        assert_eq!(one::<String>(&db, "PRAGMA journal_mode"), "wal");
        // Graphs of minutes and 5 minutes never touch the table, with or without a device.
        for sql in [
            "SELECT total(cpu*n), max(net_pk) FROM m5 INDEXED BY m5_sys WHERE t>=1 AND t<9",
            "SELECT t,n,dev FROM m1 INDEXED BY m1_sys WHERE t>=1 AND t<9 ORDER BY t",
        ] {
            let plan: String = db
                .conn
                .query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [], |r| r.get(3))
                .unwrap();
            assert!(
                plan.contains("COVERING INDEX") && !plan.contains("TEMP"),
                "{plan}"
            );
        }
        // A file without the index is not one of ours.
        db.conn.execute_batch("DROP INDEX m5_sys").unwrap();
        db.close_clean();
        assert!(matches!(tmp.open().1, OpenOutcome::Recovered { .. }));
    }

    // ---- Version 1 files and their upgrade ----------------------------------------------------------------

    /// The schema as the program of version 1 wrote it, but for the line breaks. Never change it.
    const SCHEMA_1: &str = "
        CREATE TABLE meta(key TEXT PRIMARY KEY, value) WITHOUT ROWID;
        CREATE TABLE app(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE COLLATE NOCASE, name TEXT,
            publisher TEXT, file_size INTEGER, file_mtime INTEGER, first_seen INTEGER NOT NULL);
        CREATE TABLE device(id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, key TEXT NOT NULL, name TEXT,
            UNIQUE(kind,key));
        CREATE TABLE s1(t INTEGER PRIMARY KEY, n INTEGER NOT NULL, cpu INTEGER, cpu_pk INTEGER, mem INTEGER,
            mem_pk INTEGER, mem_total INTEGER, commit_kb INTEGER, disk_r INTEGER, disk_w INTEGER,
            disk_pk INTEGER, disk_act INTEGER, disk_act_pk INTEGER, gpu INTEGER, gpu_pk INTEGER, vram INTEGER,
            vram_pk INTEGER, vram_total INTEGER, net_rx INTEGER, net_tx INTEGER, net_pk INTEGER,
            procs INTEGER, procs_pk INTEGER, threads INTEGER, handles INTEGER,
            dev BLOB NOT NULL, apps BLOB NOT NULL);
        CREATE TABLE m1(t INTEGER PRIMARY KEY, n INTEGER NOT NULL, cpu INTEGER, cpu_pk INTEGER, mem INTEGER,
            mem_pk INTEGER, mem_total INTEGER, commit_kb INTEGER, disk_r INTEGER, disk_w INTEGER,
            disk_pk INTEGER, disk_act INTEGER, disk_act_pk INTEGER, gpu INTEGER, gpu_pk INTEGER, vram INTEGER,
            vram_pk INTEGER, vram_total INTEGER, net_rx INTEGER, net_tx INTEGER, net_pk INTEGER,
            procs INTEGER, procs_pk INTEGER, threads INTEGER, handles INTEGER,
            dev BLOB NOT NULL, apps BLOB NOT NULL);
        CREATE TABLE m5(t INTEGER PRIMARY KEY, n INTEGER NOT NULL, cpu INTEGER, cpu_pk INTEGER, mem INTEGER,
            mem_pk INTEGER, mem_total INTEGER, commit_kb INTEGER, disk_r INTEGER, disk_w INTEGER,
            disk_pk INTEGER, disk_act INTEGER, disk_act_pk INTEGER, gpu INTEGER, gpu_pk INTEGER, vram INTEGER,
            vram_pk INTEGER, vram_total INTEGER, net_rx INTEGER, net_tx INTEGER, net_pk INTEGER,
            procs INTEGER, procs_pk INTEGER, threads INTEGER, handles INTEGER,
            dev BLOB NOT NULL, apps BLOB NOT NULL);
        CREATE INDEX m1_sys ON m1(t,n,cpu,cpu_pk,mem,mem_pk,mem_total,commit_kb,disk_r,disk_w,disk_pk,
            disk_act,disk_act_pk,gpu,gpu_pk,vram,vram_pk,vram_total,net_rx,net_tx,net_pk,procs,procs_pk,
            threads,handles,dev);
        CREATE INDEX m5_sys ON m5(t,n,cpu,cpu_pk,mem,mem_pk,mem_total,commit_kb,disk_r,disk_w,disk_pk,
            disk_act,disk_act_pk,gpu,gpu_pk,vram,vram_pk,vram_total,net_rx,net_tx,net_pk,procs,procs_pk,
            threads,handles,dev);
        PRAGMA application_id=1413696561; PRAGMA user_version=1;";

    /// Where the newest row of `version_1` files ends.
    const END: i64 = T0 + 600;

    /// Writes a version 1 file with rows of every level, apps, a device and a setting into `tmp`. With `clean`
    /// off it looks as after a crash: the rows are only in the log.
    fn version_1(tmp: &Temp, clean: bool) {
        make_version_1(&tmp.file(), clean);
    }

    pub(crate) fn make_version_1(file: &Path, clean: bool) {
        let conn = Connection::open(file).unwrap();
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        conn.execute_batch("PRAGMA page_size=8192; PRAGMA journal_mode=WAL")
            .unwrap();
        conn.execute_batch(&format!("BEGIN; {SCHEMA_1} COMMIT"))
            .unwrap();
        let mut g = Lcg(7);
        for (level, rows) in [(Level::S1, 600), (Level::M1, 400), (Level::M5, 500)] {
            let sql = format!(
                "INSERT INTO {}(t,n,{},dev,apps) VALUES({})",
                level.table(),
                COLS_1.join(","),
                vec!["?"; COLS_1.len() + 4].join(",")
            );
            let mut stmt = conn.prepare(&sql).unwrap();
            for t in (1..=rows).map(|i| END - i * level.secs()) {
                let row = match level {
                    Level::S1 => bench_second(&mut g, t),
                    _ => bench_coarse(&mut g, t, level.secs() as u32, true),
                };
                stmt.raw_bind_parameter(1, t).unwrap();
                stmt.raw_bind_parameter(2, row.sys.n).unwrap();
                for i in 0..COLS_1.len() {
                    // Some values are unknown.
                    let v = row.sys.v[i].filter(|_| g.next(9) > 0);
                    stmt.raw_bind_parameter(3 + i, v.map(|v| v as i64)).unwrap();
                }
                stmt.raw_bind_parameter(3 + COLS_1.len(), &row.dev).unwrap();
                stmt.raw_bind_parameter(4 + COLS_1.len(), &row.apps)
                    .unwrap();
                stmt.raw_execute().unwrap();
            }
        }
        conn.execute_batch(&format!(
            r"INSERT INTO app VALUES(1,'C:\A\a.exe','A','A Corp',100,200,5),(7,'C:\B\b.exe',NULL,NULL,NULL,NULL,6);
             INSERT INTO device VALUES(3,0,'k1','Disk 1');
             INSERT INTO meta VALUES('theme','dark'),('m1_done',{0}),('m5_done',{0}),('clean',{1});",
            END - 600,
            u8::from(clean)
        ))
        .unwrap();
        if clean {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .unwrap();
        }
    }

    pub(crate) fn version_of(path: &Path) -> i64 {
        super::version_of(path).unwrap()
    }

    /// Everything a version 1 file holds, one text per row, read from a file of any version.
    pub(crate) fn contents(path: &Path) -> Vec<String> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let id: i64 = conn
            .query_row("PRAGMA application_id", [], |r| r.get(0))
            .unwrap();
        assert_eq!(id, APP_ID);
        let level = format!("t,n,{},dev,apps", COLS_1.join(","));
        let mut out = Vec::new();
        for (table, cols, only) in [
            ("s1", level.as_str(), ""),
            ("m1", &level, ""),
            ("m5", &level, ""),
            (
                "app",
                "id,path,name,publisher,file_size,file_mtime,first_seen",
                "",
            ),
            ("device", "id,kind,key,name", ""),
            (
                "meta",
                "key,value",
                "WHERE key NOT IN ('clean','events_from')",
            ),
        ] {
            let quoted: Vec<String> = cols.split(',').map(|c| format!("quote({c})")).collect();
            let sql = format!(
                "SELECT {} FROM {table} NOT INDEXED {only} ORDER BY 1",
                quoted.join("||' '||")
            );
            let mut stmt = conn.prepare(&sql).unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            out.extend(rows.map(|r| format!("{table} {}", r.unwrap())));
        }
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
        out
    }

    /// Every table and index with its SQL on one line, sorted.
    fn objects(db: &Db) -> Vec<(String, Option<String>)> {
        let mut stmt = db
            .conn
            .prepare("SELECT name, sql FROM sqlite_master ORDER BY name")
            .unwrap();
        let rows = stmt.query_map([], |r| {
            let sql: Option<String> = r.get(1)?;
            let words = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
            Ok((r.get(0)?, sql.map(words)))
        });
        rows.unwrap().map(Result::unwrap).collect()
    }

    impl Temp {
        fn bak(&self) -> PathBuf {
            self.0.join("history.v1.bak")
        }

        fn tmp(&self) -> PathBuf {
            self.0.join("history.v1.tmp")
        }

        /// The file opens as version 2 with all of `before` in it, and the copy is of version 1.
        fn assert_upgraded(&self, before: &[String]) {
            let (db, outcome) = self.open();
            assert_eq!(outcome, OpenOutcome::Opened);
            assert_eq!(one::<i64>(&db, "PRAGMA user_version"), VERSION);
            drop(db);
            assert!(contents(&self.file()) == before, "rows have changed");
            assert_eq!(version_of(&self.bak()), 1);
            assert!(contents(&self.bak()) == before, "the copy is different");
            assert!(!self.tmp().exists() && self.damaged().is_empty());
        }

        /// Opening fails and leaves the version 1 file with all of `before` in it.
        fn assert_refused(&self, before: &[String]) -> rusqlite::Error {
            let err = open(&self.0).err().expect("an error");
            assert!(!Db::is_corruption(&err));
            assert_eq!(version_of(&self.file()), 1);
            assert!(contents(&self.file()) == before, "rows have changed");
            assert!(self.damaged().is_empty());
            err
        }
    }

    #[test]
    fn column_lists_agree() {
        assert_eq!([&COLS_1[..], &COLS_2].concat(), SYS_COLS);
    }

    #[test]
    fn version_1_is_upgraded_and_backed_up() {
        for clean in [true, false] {
            let tmp = Temp::new(&format!("upgrade-{clean}"));
            version_1(&tmp, clean);
            let before = contents(&tmp.file());
            assert_eq!(before.len(), 600 + 400 + 500 + 2 + 1 + 3);
            tmp.assert_upgraded(&before);

            // The same tables, columns and indexes as in a new file.
            let (db, _) = tmp.open();
            let new = Temp::new(&format!("upgrade-new-{clean}"));
            let (fresh, outcome) = new.open();
            assert_eq!(outcome, OpenOutcome::Created);
            assert_eq!(objects(&db), objects(&fresh));
            for db in [&db, &fresh] {
                let from = meta_int(&db.conn, "events_from").unwrap().unwrap();
                assert!((from - unix_now() as i64 - 60).abs() < 30, "{from}");
                assert!(db.set_setting("events_from", "1").is_err());
            }
            // Only an upgrade makes a copy.
            assert!(!new.bak().exists());
            assert_eq!(db.get_setting("theme").unwrap().as_deref(), Some("dark"));
            assert_eq!(db.load_facts().unwrap()[0].sign, Sign::Unknown);
            assert_eq!(
                one::<i64>(&db, "SELECT count(cpu_temp)+count(e_cpu) FROM m5"),
                0
            );
        }
    }

    #[test]
    fn upgrade_that_cannot_make_a_copy_changes_nothing() {
        let tmp = Temp::new("no-copy");
        version_1(&tmp, true);
        let before = contents(&tmp.file());
        // A folder where the copy goes.
        fs::create_dir(tmp.bak()).unwrap();
        tmp.assert_refused(&before);
        assert!(!tmp.tmp().exists() && tmp.bak().is_dir());
        fs::remove_dir(tmp.bak()).unwrap();
        // One where it is written first.
        fs::create_dir(tmp.tmp()).unwrap();
        tmp.assert_refused(&before);
        fs::remove_dir(tmp.tmp()).unwrap();
        // A file there that another program holds.
        fs::write(tmp.tmp(), b"x").unwrap();
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(tmp.tmp())
            .unwrap();
        tmp.assert_refused(&before);
        drop(hold);
        // Room for the copy, but not for 1 GiB more.
        FREE.set(Some(GIB + 1000));
        let err = tmp.assert_refused(&before);
        FREE.set(None);
        assert_eq!(err.sqlite_error_code(), Some(ErrorCode::DiskFull));
        assert!(!tmp.bak().exists());
        // Nothing in the way any more.
        tmp.assert_upgraded(&before);
    }

    /// The disk fills up in the middle of the upgrade itself.
    #[test]
    fn upgrade_on_a_full_disk_is_taken_back() {
        let tmp = Temp::new("full");
        version_1(&tmp, true);
        let before = contents(&tmp.file());
        let conn = Connection::open(tmp.file()).unwrap();
        let pages: i64 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        for more in [0, 1, 3, 6] {
            conn.query_row(
                &format!("PRAGMA max_page_count={}", pages + more),
                [],
                |_| Ok(()),
            )
            .unwrap();
            let err = migrate(&conn, 1).unwrap_err();
            assert_eq!(err.sqlite_error_code(), Some(ErrorCode::DiskFull));
            assert!(conn.is_autocommit());
        }
        drop(conn);
        assert_eq!(version_of(&tmp.file()), 1);
        assert!(contents(&tmp.file()) == before);
        tmp.assert_upgraded(&before);
    }

    /// Everything a kill can leave behind, one after the other.
    #[test]
    fn killed_at_any_step_of_the_upgrade() {
        let tmp = Temp::new("killed");
        version_1(&tmp, false);
        let before = contents(&tmp.file());

        // While the copy is written: a part of a file, which can even look like a database.
        let a = tmp.crash("killed-a");
        fs::write(a.tmp(), [0x53u8; 100_000]).unwrap();
        a.assert_upgraded(&before);

        // After the copy has its name, before the upgrade. It is made again, from the file as it is now.
        let b = tmp.crash("killed-b");
        fs::write(b.bak(), b"an older copy").unwrap();
        b.assert_upgraded(&before);

        // In the upgrade, with a part of it in the log already.
        let conn = Connection::open(tmp.file()).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA cache_size=1; BEGIN")
            .unwrap();
        conn.execute_batch(&version_2()).unwrap();
        conn.execute_batch("PRAGMA user_version=2").unwrap();
        let c = tmp.crash("killed-c");
        let log = fs::metadata(c.0.join("history.db-wal")).unwrap().len();
        assert!(log > 100_000, "nothing of it was written");
        assert_eq!(version_of(&c.file()), 1);
        c.assert_upgraded(&before);

        // After it is complete, with all of it in the log and nothing in the file.
        conn.execute_batch("INSERT INTO meta VALUES('events_from',5); COMMIT")
            .unwrap();
        let d = tmp.crash("killed-d");
        let (db, outcome) = d.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        drop(db);
        assert_eq!(version_of(&d.file()), VERSION);
        assert!(contents(&d.file()) == before);
    }

    /// The new program has changed the history, and then the old one has to go on with it.
    #[test]
    fn the_old_program_gets_its_history_back() {
        for clean in [true, false] {
            let tmp = Temp::new(&format!("back-{clean}"));
            version_1(&tmp, true);
            let old = contents(&tmp.file());
            // From an earlier time, and not of this history.
            fs::write(tmp.bak(), b"an older copy").unwrap();
            let before = Before::look(&tmp.0).unwrap();
            assert!(before.goes_up());
            // Not changed yet: all stays, but for a copy that was cut off.
            fs::write(tmp.tmp(), b"half").unwrap();
            assert_eq!(go_back(&tmp.0, before), Ok(None));
            assert!(version_of(&tmp.file()) == 1 && tmp.damaged().is_empty());
            assert!(!tmp.tmp().exists());

            let (mut db, _) = tmp.open();
            db.write_rows(Level::S1, &[s1(END + 5, 1)]).unwrap();
            match clean {
                true => db.close_clean(),
                // Ended by force: what is new is only in the log.
                false => drop(db),
            }
            let new = contents(&tmp.file());
            assert_eq!(new.len(), old.len() + 1);
            let told = go_back(&tmp.0, before).unwrap();
            assert_eq!(version_of(&tmp.file()), 1);
            assert!(contents(&tmp.file()) == old, "the history has changed");
            let [kept] = &tmp.damaged()[..] else {
                panic!("{:?}", tmp.damaged());
            };
            assert_eq!(told.as_ref(), Some(kept));
            assert_eq!(version_of(kept), VERSION);
            assert!(contents(kept) == new, "what was new is lost");
            assert!(!tmp.bak().exists() && !with(&tmp.file(), "-wal").exists());
            // A second time there is nothing to do, and the next try is as the first.
            go_back(&tmp.0, before).unwrap();
            assert!(contents(&tmp.file()) == old);
            let before = Before::look(&tmp.0).unwrap();
            assert!(before.goes_up());
            tmp.open().0.close_clean();
            go_back(&tmp.0, before).unwrap();
            assert!(contents(&tmp.file()) == old && tmp.damaged().len() == 2);
        }
    }

    #[test]
    fn a_history_that_was_not_changed_stays() {
        let tmp = Temp::new("back-same");
        // None before: the one that began stays.
        let before = Before::look(&tmp.0).unwrap();
        assert!(!before.goes_up());
        tmp.open().0.close_clean();
        let file = fs::read(tmp.file()).unwrap();
        go_back(&tmp.0, before).unwrap();
        // The same version.
        let before = Before::look(&tmp.0).unwrap();
        assert!(!before.goes_up());
        go_back(&tmp.0, before).unwrap();
        assert!(fs::read(tmp.file()).unwrap() == file && tmp.damaged().is_empty());
        // Not readable, before and after.
        fs::write(tmp.file(), b"no history").unwrap();
        let before = Before::look(&tmp.0).unwrap();
        assert!(!before.goes_up());
        go_back(&tmp.0, before).unwrap();
        assert_eq!(fs::read(tmp.file()).unwrap(), b"no history");
    }

    /// The new program found it damaged, kept it and began anew. So does the old one: an old copy is not
    /// taken for the history.
    #[test]
    fn a_history_that_began_anew_is_set_aside() {
        let tmp = Temp::new("back-damaged");
        version_1(&tmp, true);
        fs::copy(tmp.file(), tmp.bak()).unwrap();
        let before = Before::look(&tmp.0).unwrap();
        fs::write(tmp.file(), [0xA5; 9000]).unwrap();
        let (db, outcome) = tmp.open();
        assert!(matches!(outcome, OpenOutcome::Recovered { .. }));
        db.close_clean();
        go_back(&tmp.0, before).unwrap();
        assert!(!tmp.file().exists() && tmp.bak().exists());
        assert_eq!(tmp.damaged().len(), 2);
    }

    /// The new program found damage where the old one had seen none. The old one gets the same file back.
    #[test]
    fn a_history_that_only_the_new_program_refused_comes_back() {
        for clean in [true, false] {
            let tmp = Temp::new(&format!("back-refused-{clean}"));
            version_1(&tmp, clean);
            let conn = Connection::open(tmp.file()).unwrap();
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
                .unwrap();
            conn.execute_batch("DROP TABLE device").unwrap();
            if clean {
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                    .unwrap();
            }
            drop(conn);
            let old = fs::read(tmp.file()).unwrap();
            let before = Before::look(&tmp.0).unwrap();
            let (db, outcome) = tmp.open();
            assert!(matches!(outcome, OpenOutcome::Recovered { .. }));
            db.close_clean();
            let kept = go_back(&tmp.0, before).unwrap().unwrap();
            // Its log is in the file now, so that a power cut finds either this one or the newer.
            assert!(
                !clean || fs::read(tmp.file()).unwrap() == old,
                "it is another history"
            );
            assert_eq!(log_size(&tmp.file()), Ok(0));
            assert_eq!(tmp.damaged(), std::slice::from_ref(&kept));
            assert_eq!(version_of(&kept), VERSION);
            // With what is only in its log.
            let conn = Connection::open(tmp.file()).unwrap();
            let sql = "SELECT count(*) FROM s1";
            let rows = conn.query_row(sql, [], |r| r.get::<_, i64>(0));
            assert_eq!(rows, Ok(600));
        }
    }

    /// A history that cannot be read now is not a damaged one: see `Before::look`.
    #[test]
    fn a_history_in_use_is_not_taken_for_damaged() {
        let tmp = Temp::new("look-busy");
        version_1(&tmp, false);
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(tmp.file())
            .unwrap();
        assert!(Before::look(&tmp.0).is_err());
        drop(held);
        // As after a kill: the log is there, and what tells about it is not.
        let _ = fs::remove_file(with(&tmp.file(), "-shm"));
        assert!(Before::look(&tmp.0).unwrap().goes_up());
        // This is one, and says so for good.
        fs::write(tmp.file(), [0xA5; 9000]).unwrap();
        let _ = fs::remove_file(with(&tmp.file(), "-wal"));
        assert_eq!(Before::look(&tmp.0).unwrap().version, Some(0));
    }

    #[test]
    fn only_what_the_disk_has_lost_is_damage() {
        let of = std::io::Error::from_raw_os_error;
        assert!([23, 483, 1392].into_iter().all(|e| is_lost(&of(e))));
        // Denied, in use, locked, not ready, a general failure.
        assert!(![5, 32, 33, 21, 31].into_iter().any(|e| is_lost(&of(e))));
        assert!(!is_lost(&std::io::Error::other("no number")));
    }

    /// SQLite's check calls a page that it cannot read damaged, too.
    #[test]
    fn a_page_that_cannot_be_read_now_is_not_damage() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{LockFile, UnlockFile};
        let tmp = Temp::new("busy-page");
        let (mut db, _) = tmp.open();
        let rows: Vec<Row> = (0..3000).map(|t| s1(t, 100)).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        db.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        drop(db); // not clean, so it is checked
        let file = fs::File::open(tmp.file()).unwrap();
        let h = HANDLE(file.as_raw_handle());
        let last = file.metadata().unwrap().len() as u32 - 100;
        // SAFETY: plain calls on an open handle.
        unsafe { LockFile(h, last, 0, 100, 0) }.unwrap();
        let err = open(&tmp.0).err().expect("an error");
        assert!(!Db::is_corruption(&err), "{err:?}");
        assert!(tmp.damaged().is_empty());
        unsafe { UnlockFile(h, last, 0, 100, 0) }.unwrap();
        let (db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 3000);
    }

    #[test]
    fn a_history_that_cannot_go_back_stays_whole() {
        let tmp = Temp::new("back-held");
        version_1(&tmp, true);
        let before = Before::look(&tmp.0).unwrap();
        tmp.open().0.close_clean();
        let new = contents(&tmp.file());
        let hold = |path: PathBuf| {
            let mut file = fs::OpenOptions::new();
            file.read(true).share_mode(3).open(path).unwrap()
        };
        // Each cannot be renamed or replaced.
        for held in [tmp.file(), tmp.bak()] {
            let held = hold(held);
            assert!(go_back(&tmp.0, before).is_err());
            drop(held);
            assert!(contents(&tmp.file()) == new && version_of(&tmp.bak()) == 1);
            assert!(tmp.damaged().is_empty());
        }
        // Another program reads it: the log cannot be emptied.
        let other = Connection::open(tmp.file()).unwrap();
        other
            .execute_batch("INSERT INTO meta VALUES('x',1); BEGIN; SELECT * FROM meta")
            .unwrap();
        assert!(go_back(&tmp.0, before).is_err());
        assert_eq!(version_of(&tmp.file()), VERSION);
        drop(other);
        go_back(&tmp.0, before).unwrap();
        assert_eq!(version_of(&tmp.file()), 1);
    }

    /// What a power cut leaves at each step of `go_back`: the new program, which is still the installed one
    /// then, opens it with everything in it.
    #[test]
    fn killed_at_any_step_of_the_way_back() {
        let tmp = Temp::new("back-killed");
        version_1(&tmp, true);
        let old = contents(&tmp.file());
        let before = Before::look(&tmp.0).unwrap();
        drop(tmp.open());
        let opens = |tmp: &Temp| {
            let (db, outcome) = tmp.open();
            assert_eq!(outcome, OpenOutcome::Opened);
            drop(db);
            assert!(contents(&tmp.file()) == old && version_of(&tmp.file()) == VERSION);
        };
        // The log is in the file.
        let conn = Connection::open(tmp.file()).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        drop(conn);
        opens(&tmp);
        // It has a second name, by which it goes on to be the same.
        let kept = free_name(&tmp.file(), "20261228-000000").unwrap();
        fs::hard_link(tmp.file(), &kept).unwrap();
        opens(&tmp);
        // Tried again from there.
        go_back(&tmp.0, before).unwrap();
        assert!(contents(&tmp.file()) == old && version_of(&tmp.file()) == 1);
        assert_eq!(version_of(&kept), VERSION);
        // The older file has its place, and the new program is still the installed one.
        opens(&tmp);
        assert_eq!(version_of(&tmp.bak()), 1);
    }

    type Uses = Vec<(u32, u64, u64)>;

    fn uses(row: &Row, dev: u32) -> Option<(u32, Uses)> {
        pack::use_of(&row.by_dev, dev).map(|d| (d.secs, d.apps))
    }

    fn with_use(t: i64, apps: &[(u32, u64, u64)]) -> Row {
        let one = |dev, apps: &[(u32, u64, u64)]| DevUse {
            dev,
            secs: 1,
            apps: apps.to_vec(),
        };
        Row {
            by_dev: pack::encode_use(&[one(3, apps), one(4, &[(9, 1, 1)])]),
            ..s1(t, 100)
        }
    }

    #[test]
    fn a_version_2_file_opens_and_records_on() {
        let tmp = Temp::new("version-2");
        version_1(&tmp, true);
        let conn = Connection::open(tmp.file()).unwrap();
        conn.execute_batch(&version_2()).unwrap();
        conn.execute_batch("PRAGMA user_version=2").unwrap();
        drop(conn);
        let before = contents(&tmp.file());

        let (mut db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(version_of(&tmp.file()), VERSION);
        assert!(contents(&tmp.file()) == before);
        assert!(backup_path(&tmp.file(), 2, "bak").exists());

        // Nothing is known for the old rows, and what is new goes through all levels.
        let old = read_rows(&db.conn, Level::S1, END - 1, END, 1).unwrap();
        assert!(old[0].by_dev.is_empty() && !old[0].apps.is_empty());
        let rows: Vec<Row> = (0..600).map(|i| with_use(END + i, &[(7, 10, 1)])).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        for _ in 0..3 {
            db.roll_and_prune(END + 700).unwrap();
        }
        for (level, secs) in [(Level::S1, 1), (Level::M1, 60), (Level::M5, 300)] {
            let row = db.moment(level, END + 300).unwrap().unwrap().0;
            let want = (secs, vec![(7, 10 * u64::from(secs), u64::from(secs))]);
            assert_eq!(uses(&row, 3), Some(want), "{level:?}");
            let row = db.moment(level, END - 600).unwrap().unwrap().0;
            assert_eq!(uses(&row, 3), None, "{level:?}");
        }
    }

    #[test]
    fn a_version_3_file_gets_the_ai_tables_and_a_copy() {
        let tmp = Temp::new("version-3");
        let (db, _) = tmp.open();
        db.set_setting("theme", "dark").unwrap();
        db.conn
            .execute_batch(
                "DROP TABLE ai_client; DROP TABLE ai_log; DROP TABLE flag; DROP TABLE alert;
                 DROP TABLE app_day; DROP TABLE held;
                 PRAGMA user_version=3",
            )
            .unwrap();
        db.close_clean();

        let (db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(version_of(&tmp.file()), VERSION);
        assert_eq!(version_of(&backup_path(&tmp.file(), 3, "bak")), 3);
        assert_eq!(db.get_setting("theme").unwrap().as_deref(), Some("dark"));
        let new = Temp::new("version-3-new");
        assert_eq!(objects(&db), objects(&new.open().0));
    }

    #[test]
    fn a_version_4_file_gets_the_alerts_and_keeps_everything() {
        let tmp = Temp::new("version-4");
        let (mut db, _) = tmp.open();
        db.insert_app(7, r"C:\a.exe", 5).unwrap();
        db.set_setting("theme", "dark").unwrap();
        db.write_rows(Level::S1, &[s1(600, 1), s1(601, 2)]).unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO event VALUES(3,600,600,18,7,'k','a.exe','',2,0);
                 INSERT INTO flag(client,made,kind,key,about,subject,level,reason,evidence,suggest,state)
                 VALUES(1,600,0,'k','7','a',0,'r','',0,2);
                 DROP TABLE alert; DROP TABLE app_day; DROP TABLE held; PRAGMA user_version=4",
            )
            .unwrap();
        // As after a crash of the PC: the file was not closed.
        drop(db);
        let before = contents(&tmp.file());

        let (mut db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(version_of(&tmp.file()), VERSION);
        assert_eq!(version_of(&backup_path(&tmp.file(), 4, "bak")), 4);
        assert!(contents(&tmp.file()) == before);
        let kept =
            "SELECT (SELECT count(*) FROM event) + (SELECT count(*) FROM flag WHERE state=2)";
        assert_eq!(one::<i64>(&db, kept), 2);
        let new = Temp::new("version-4-new");
        assert_eq!(objects(&db), objects(&new.open().0));
        // It records on, and opens again.
        db.write_rows(Level::S1, &[s1(602, 3)]).unwrap();
        db.close_clean();
        let (db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 3);
    }

    /// Version 5 to 6: copied first, and a disk that fills or a kill in the middle changes nothing.
    #[test]
    fn a_version_5_file_gets_the_days_and_what_is_held() {
        let tmp = Temp::new("version-5");
        let (mut db, _) = tmp.open();
        db.set_setting("theme", "dark").unwrap();
        db.write_rows(Level::S1, &[s1(600, 1), s1(601, 2)]).unwrap();
        db.conn
            .execute_batch("DROP TABLE app_day; DROP TABLE held; PRAGMA user_version=5; VACUUM")
            .unwrap();
        db.close_clean();
        let before = contents(&tmp.file());

        let conn = Connection::open(tmp.file()).unwrap();
        let pages: i64 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        conn.query_row(&format!("PRAGMA max_page_count={pages}"), [], |_| Ok(()))
            .unwrap();
        let err = migrate(&conn, 5).unwrap_err();
        assert_eq!(err.sqlite_error_code(), Some(ErrorCode::DiskFull));
        drop(conn);
        assert_eq!(version_of(&tmp.file()), 5);

        // Killed while the upgrade is in the log, not committed.
        let conn = Connection::open(tmp.file()).unwrap();
        conn.execute_batch(
            "PRAGMA cache_size=1; BEGIN; CREATE TABLE app_day(app); CREATE TABLE held(pid);
             PRAGMA user_version=6",
        )
        .unwrap();
        let killed = tmp.crash("version-5-killed");
        drop(conn);
        assert_eq!(version_of(&killed.file()), 5);

        for tmp in [&tmp, &killed] {
            let (db, outcome) = tmp.open();
            assert_eq!(outcome, OpenOutcome::Opened);
            assert_eq!(version_of(&tmp.file()), VERSION);
            assert_eq!(version_of(&backup_path(&tmp.file(), 5, "bak")), 5);
            assert!(contents(&tmp.file()) == before);
            let new = Temp::new("version-5-new");
            assert_eq!(objects(&db), objects(&new.open().0));
        }
    }

    #[test]
    fn a_new_5_minute_row_has_its_day_added_up_again() {
        let tmp = Temp::new("days");
        let (mut db, _) = tmp.open();
        let mark = |db: &Db| meta_int(&db.conn, "days_done").unwrap();
        set_meta(&db.conn, "days_done", 10 * 86_400).unwrap();
        db.write_rows(Level::S1, &[s1(3 * 86_400 + 5, 1)]).unwrap();
        assert_eq!(mark(&db), Some(10 * 86_400));
        // Rolled up into M5 from there.
        db.roll_and_prune(3 * 86_400 + 700).unwrap();
        assert_eq!(mark(&db), Some(3 * 86_400));
        db.write_rows(Level::M5, &[s1(86_400 + 300, 1)]).unwrap();
        assert_eq!(mark(&db), Some(86_400));
        assert!(db.set_setting("days_done", "0").is_err());

        db.conn
            .execute_batch("INSERT INTO app_day VALUES(1,1,1,1,1,1,1,1,1)")
            .unwrap();
        clear_history(&db.conn).unwrap();
        assert_eq!(mark(&db), None);
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM app_day"), 0);
    }

    #[test]
    fn use_of_a_device_is_stored_rolled_up_and_deleted() {
        let tmp = Temp::new("by-dev");
        let (mut db, _) = tmp.open();
        // In this minute the use is known for 40 seconds, and the disk came in its second half.
        let rows: Vec<Row> = (0..60)
            .map(|i| match i {
                0..20 => s1(600 + i, 1),
                20..30 => with_use(600 + i, &[]),
                _ => with_use(600 + i, &[(0, 1, 0), (7, 100, 0)]),
            })
            .collect();
        db.write_rows(Level::S1, &rows).unwrap();
        db.roll_and_prune(700).unwrap();
        let minute = db.moment(Level::M1, 630).unwrap().unwrap().0;
        assert_eq!(uses(&minute, 3), Some((40, vec![(0, 30, 0), (7, 3000, 0)])));
        assert_eq!(uses(&minute, 5), None);

        // In parts of 20 seconds: the first is not known, which is no row.
        let parts = db.dev_rows(Level::S1, 600, 660, 3, 20).unwrap();
        let parts: Vec<_> = parts.iter().map(|r| (r.t, uses(r, 3).unwrap())).collect();
        assert_eq!(parts[0], (639, (20, vec![(0, 10, 0), (7, 1000, 0)])));
        assert_eq!(parts[1], (659, (20, vec![(0, 20, 0), (7, 2000, 0)])));
        assert_eq!(parts.len(), 2);
        assert!(db.dev_rows(Level::S1, 600, 660, 5, 20).unwrap().is_empty());

        // Written again without it: what was there is no longer true.
        db.write_rows(Level::S1, &[s1(659, 1)]).unwrap();
        assert_eq!(
            uses(&db.moment(Level::S1, 659).unwrap().unwrap().0, 3),
            None
        );

        // It goes with its row, and with the history.
        let count = |db: &Db, t: &str| one::<i64>(db, &format!("SELECT count(*) FROM {t}"));
        db.roll_and_prune(700 + KEEP_S1).unwrap();
        assert_eq!((count(&db, "s1"), count(&db, "s1_dev")), (0, 0));
        assert_eq!(count(&db, "m1_dev"), 1);
        clear_history(&db.conn).unwrap();
        assert_eq!((count(&db, "m1_dev"), count(&db, "m5_dev")), (0, 0));
    }

    #[test]
    fn damaged_version_1_file_is_kept_and_not_upgraded() {
        // With the clean mark the damage is only found while copying.
        for clean in [true, false] {
            let tmp = Temp::new(&format!("damaged-v1-{clean}"));
            version_1(&tmp, true);
            let conn = Connection::open(tmp.file()).unwrap();
            let root: u32 = conn
                .query_row(
                    "SELECT rootpage FROM sqlite_master WHERE name='m1'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            conn.execute("UPDATE meta SET value=?1 WHERE key='clean'", [clean])
                .unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .unwrap();
            drop(conn);
            let mut file = fs::OpenOptions::new().write(true).open(tmp.file()).unwrap();
            file.seek(SeekFrom::Start(u64::from(root - 1) * 8192))
                .unwrap();
            file.write_all(&[0xA5; 8192]).unwrap();
            drop(file);
            let damaged = fs::read(tmp.file()).unwrap();

            let (db, outcome) = tmp.open();
            let OpenOutcome::Recovered { kept } = outcome else {
                panic!("{outcome:?}");
            };
            assert!(fs::read(kept).unwrap() == damaged, "the file was changed");
            assert_eq!(one::<i64>(&db, "PRAGMA user_version"), VERSION);
            assert!(!tmp.bak().exists() && !tmp.tmp().exists());
        }
    }

    #[test]
    fn copy_goes_after_a_month_and_with_the_history() {
        let tmp = Temp::new("old-copy");
        version_1(&tmp, true);
        tmp.open().0.close_clean();
        let age = |days: u64| {
            let file = fs::OpenOptions::new().write(true).open(tmp.bak()).unwrap();
            let time = SystemTime::now() - Duration::from_secs(days * 86_400);
            file.set_modified(time).unwrap();
        };
        fs::write(tmp.tmp(), b"never finished").unwrap();
        age(29);
        let (db, _) = tmp.open();
        assert!(tmp.bak().exists() && !tmp.tmp().exists());
        // Not after an unclean stop: it may be needed.
        age(31);
        drop(db);
        tmp.open().0.close_clean();
        assert!(tmp.bak().exists());
        tmp.open().0.close_clean();
        assert!(!tmp.bak().exists());

        fs::write(tmp.bak(), b"history").unwrap();
        let (mut db, _) = tmp.open();
        clear_history(db.conn()).unwrap();
        assert!(!tmp.bak().exists());
    }

    #[test]
    fn clear_history_keeps_the_rest() {
        let tmp = Temp::new("clear");
        let (mut db, _) = tmp.open();
        let dev = db.device_id(0, "k", "Disk").unwrap();
        db.insert_app(1, r"C:\a.exe", 10).unwrap();
        db.set_setting("theme", "dark").unwrap();
        let rows: Vec<Row> = (0..100_000).map(|i| s1(T0 + i, 5)).collect();
        db.write_rows(Level::S1, &rows).unwrap();
        db.write_rows(Level::M1, &rows[..10]).unwrap();
        db.write_rows(Level::M5, &rows[..10]).unwrap();
        db.conn()
            .execute_batch(&format!(
                "INSERT INTO space VALUES({dev},1,2,3);
                 INSERT INTO disk_health(dev,t,state) VALUES({dev},1,0);
                 INSERT INTO rule(kind,path,made) VALUES(1,'x',1);
                 INSERT INTO event(t,until,kind,key,subject,detail,n,read) VALUES(1,1,1,'','','',1,0);"
            ))
            .unwrap();
        let before = settled(&db);
        clear_history(db.conn()).unwrap();
        assert!(db.size_bytes() < 300_000 && before > 1.0, "{before} MB");
        for (table, n) in [
            ("s1", 0),
            ("m1", 0),
            ("m5", 0),
            ("space", 0),
            ("disk_health", 1),
            ("rule", 1),
            ("event", 1),
            ("app", 1),
            ("device", 1),
        ] {
            assert_eq!(one::<i64>(&db, &format!("SELECT count(*) FROM {table}")), n);
        }
        assert_eq!(db.get_setting("theme").unwrap().as_deref(), Some("dark"));
        db.write_rows(Level::S1, &[s1(T0 + 200_000, 5)]).unwrap();
        db.roll_and_prune(T0 + 200_100).unwrap();
        assert_eq!(one::<i64>(&db, "SELECT count(*) FROM s1"), 1);
        db.close_clean();
        assert_eq!(tmp.open().1, OpenOutcome::Opened);
    }

    /// Rows from before the upgrade say nothing about temperature and energy, and stay that way next to
    /// new ones that do.
    #[test]
    fn old_and_new_rows_roll_up_and_plot_together() {
        let tmp = Temp::new("mixed");
        version_1(&tmp, true);
        let (mut db, _) = tmp.open();
        // The last 600 seconds are of version 1. The next 600 are new, the first of them within an old minute.
        db.conn()
            .execute(&format!("DELETE FROM s1 WHERE t>={}", END - 30), [])
            .unwrap();
        let new: Vec<Row> = (END - 30..END + 600)
            .map(|t| {
                let mut r = s1(t, 100);
                r.sys.v[S_CPU_TEMP] = Some(500);
                r.sys.v[S_E_CPU] = Some(400);
                r.sys.v[S_E_LOSS] = Some(50);
                let app = [(A_CPU, 9), (A_ENERGY, 30), (A_MEM, 5), (A_PROCS, 1)];
                r.apps = pack::encode(&[entry(1, &app)], true);
                r.dev = pack::encode(&[entry(3, &[(D_DISK_R, 1), (D_TEMP, 380)])], true);
                r
            })
            .collect();
        db.write_rows(Level::S1, &new).unwrap();
        db.conn()
            .execute_batch(
                "DELETE FROM m1; DELETE FROM m5; UPDATE meta SET value=0 WHERE key LIKE 'm%_done'",
            )
            .unwrap();
        db.roll_and_prune(END + 700).unwrap();

        let (old, _) = db.moment(Level::M1, END - 120).unwrap().unwrap();
        assert!(old.sys.v[S_CPU].is_some());
        assert_eq!(old.sys.v[S_CPU_TEMP..], [None; 7]);
        // Half of this minute is known: it has the temperature of that half, not half of it.
        let (half, apps) = db.moment(Level::M1, END - 60).unwrap().unwrap();
        assert_eq!((half.sys.n, half.sys.v[S_CPU_TEMP]), (60, Some(500)));
        assert_eq!(half.sys.v[S_E_CPU], Some(30 * 400));
        assert_eq!(
            (half.sys.v[S_E_GPU], half.sys.v[S_POWER_PK]),
            (None, Some(450))
        );
        let app = apps.iter().find(|a| a.id == 1).unwrap();
        assert_eq!(app.v[A_ENERGY], 30 * 30);
        let (_, devs) = pack::decode(&half.dev).unwrap();
        let disk = devs.iter().find(|d| d.id == 3).unwrap();
        assert_eq!((disk.v[D_TEMP], dev_peak(disk, D_TEMP_PK, 60)), (380, 380));
        assert_eq!(disk.mask >> D_TEMP_PK & 1, 0, "a flat peak is not stored");

        for (level, first) in [
            (Level::S1, END - 30),
            (Level::M1, END - 60),
            (Level::M5, END - 300),
        ] {
            let step = level.secs();
            let ask = |measure, dev| {
                db.graph(level, END - 600, END + 600, 1200, measure, dev)
                    .unwrap()
            };
            for (pts, avg) in [
                (ask(Measure::Temp, None), 500.0),
                (ask(Measure::Temp, Some(3)), 380.0),
            ] {
                assert_eq!(pts[0].t, first, "{level:?}");
                assert_eq!(pts.len() as i64, (END + 600 - first) / step);
                assert!(pts.iter().all(|p| (p.avg, p.peak) == (avg, avg)), "{pts:?}");
            }
            let pts = ask(Measure::Power, None);
            assert_eq!(pts[0].t, first);
            assert_eq!((pts.last().unwrap().avg, pts[0].peak), (450.0, 450.0));
            assert!(pts.iter().all(|p| p.avg > 0.0));
            // Old and new rows both have the CPU.
            assert_eq!(ask(Measure::Cpu, None)[0].t, END - 600);
        }
    }

    /// A number for all that a version 1 file holds, for files too big for `contents`.
    fn digest(path: &Path) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let conn = Connection::open(path).unwrap();
        let mut hash = DefaultHasher::new();
        let level = format!("t,n,{},dev,apps", COLS_1.join(","));
        for (table, cols) in [
            ("s1", level.as_str()),
            ("m1", &level),
            ("m5", &level),
            (
                "app",
                "id,path,name,publisher,file_size,file_mtime,first_seen",
            ),
            ("device", "id,kind,key,name"),
        ] {
            let sql = format!("SELECT {cols} FROM {table} NOT INDEXED ORDER BY 1");
            let mut stmt = conn.prepare(&sql).unwrap();
            let n = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(r) = rows.next().unwrap() {
                for i in 0..n {
                    let v = r.get_ref(i).unwrap();
                    v.data_type().to_string().hash(&mut hash);
                    match v {
                        ValueRef::Integer(i) => i.hash(&mut hash),
                        ValueRef::Text(b) | ValueRef::Blob(b) => b.hash(&mut hash),
                        _ => {}
                    }
                }
            }
        }
        hash.finish()
    }

    /// The version 1 file for the measurements: `history.db` in the folder `TC_V1`, made by a program of
    /// version 1. It is only copied.
    fn big_version_1(tmp: &Temp) {
        let dir = std::env::var_os("TC_V1").expect("TC_V1: a folder with a version 1 history.db");
        fs::copy(Path::new(&dir).join("history.db"), tmp.file()).unwrap();
    }

    #[test]
    #[ignore = "measurement on the file in TC_V1; run in a release build"]
    fn measure_upgrade() {
        use windows::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let peak = || {
            let mut c = PROCESS_MEMORY_COUNTERS::default();
            let size = size_of_val(&c) as u32;
            // SAFETY: `c` outlives the call.
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) }.unwrap();
            c.PeakPagefileUsage as f64 / 1e6
        };
        let tmp = Temp::new("measure-upgrade");
        big_version_1(&tmp);
        let size = |p: &Path| fs::metadata(p).map_or(0, |m| m.len());
        let before = size(&tmp.file());
        let first = digest(&tmp.file());
        let _ = fs::remove_file(tmp.0.join("history.db-wal"));
        let (memory, dir) = (peak(), tmp.0.clone());
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let theirs = done.clone();
        let most = std::thread::spawn(move || {
            let mut most = 0;
            while !theirs.load(std::sync::atomic::Ordering::Relaxed) {
                let files = fs::read_dir(&dir).unwrap().flatten();
                let now: u64 = files.map(|f| size(&f.path())).sum();
                most = most.max(now);
                std::thread::sleep(Duration::from_millis(5));
            }
            most
        });
        let begun = Instant::now();
        let (db, outcome) = tmp.open();
        let took = begun.elapsed();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(outcome, OpenOutcome::Opened);
        let mb = |n: u64| n as f64 / 1e6;
        println!("opened in {took:?}, the copy included");
        println!(
            "file {:.1} MB, now {:.1} MB, copy {:.1} MB, most in the folder {:.1} MB",
            mb(before),
            mb(db.size_bytes()),
            mb(size(&tmp.bak())),
            mb(most.join().unwrap())
        );
        println!("peak memory {memory:.1} MB before, {:.1} MB after", peak());
        db.close_clean();
        println!("file {:.1} MB after a clean stop", mb(size(&tmp.file())));
        let begun = Instant::now();
        drop(tmp.open());
        println!("opened again in {:?}", begun.elapsed());
        assert_eq!((digest(&tmp.file()), digest(&tmp.bak())), (first, first));
    }

    /// The process that `killed_for_real` kills.
    #[test]
    #[ignore = "started by another test"]
    fn upgrade_child() {
        if let Some(dir) = std::env::var_os("TC_CHILD") {
            let _ = open(Path::new(&dir)).unwrap();
        }
    }

    /// Ends a program in the middle of the upgrade, at `TC_KILL_MS` (a list of times).
    #[test]
    #[ignore = "uses the file in TC_V1; run in a release build"]
    fn killed_for_real() {
        let times = std::env::var("TC_KILL_MS").unwrap_or("100,300,600".into());
        let mut first = None;
        for ms in times.split(',') {
            let tmp = Temp::new("killed-for-real");
            big_version_1(&tmp);
            let first = *first.get_or_insert_with(|| digest(&tmp.file()));
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "db::tests::upgrade_child", "--ignored"])
                .env("TC_CHILD", &tmp.0)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(ms.trim().parse().unwrap()));
            let ended = child.try_wait().unwrap().is_some();
            let _ = child.kill();
            child.wait().unwrap();
            let state = (tmp.tmp().exists(), tmp.bak().exists());
            let version = version_of(&tmp.file());
            println!("{ms} ms: ended {ended}, (tmp, bak) {state:?}, version {version}");
            assert!(version == 1 || (version == VERSION && state == (false, true)));
            let (db, outcome) = tmp.open();
            assert_eq!(outcome, OpenOutcome::Opened);
            assert_eq!(one::<i64>(&db, "PRAGMA user_version"), VERSION);
            drop(db);
            assert_eq!((digest(&tmp.file()), digest(&tmp.bak())), (first, first));
            assert!(!tmp.tmp().exists() && tmp.damaged().is_empty());
        }
    }

    // ---- Speed and size on a database of realistic size -------------------------------------------------

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, below: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % below
        }
    }

    const APPS: u32 = 130;

    fn bench_sys(g: &mut Lcg, n: u32) -> SysVals {
        let mut sys = SysVals {
            n,
            ..SysVals::default()
        };
        for (i, v) in sys.v.iter_mut().enumerate() {
            *v = Some(match SYS_COLS[i] {
                "mem" | "mem_pk" | "commit_kb" | "vram" | "vram_pk" => 9_000_000 + g.next(900_000),
                "mem_total" | "vram_total" => 33_000_000,
                "disk_r" | "disk_w" | "net_rx" | "net_tx" => g.next(3_000_000) * u64::from(n),
                "disk_pk" | "net_pk" => g.next(40_000_000),
                "procs" | "procs_pk" => 280 + g.next(20),
                "threads" => 4000 + g.next(500),
                "handles" => 120_000 + g.next(9000),
                _ => g.next(6000),
            });
        }
        sys
    }

    /// Two disks and one GPU. Rolled-up rows (`n` above 1) carry peaks.
    fn bench_dev(g: &mut Lcg, n: u64) -> Vec<u8> {
        use crate::model::{D_DISK_ACT, D_DISK_ACT_PK, D_VRAM, D_VRAM_PK, D_VRAM_TOTAL};
        let mut list = Vec::new();
        for id in [1, 2] {
            let (r, w, act) = (g.next(2_000_000) * n, g.next(1_000_000) * n, g.next(3000));
            let mut f = vec![(D_DISK_R, r), (D_DISK_W, w), (D_DISK_ACT, act)];
            if n > 1 {
                f.extend([(D_DISK_PK, (r + w) / n * 6), (D_DISK_ACT_PK, act + 4000)]);
            }
            list.push(entry(id, &f));
        }
        let (gpu, vram) = (g.next(4000), 2_000_000 + g.next(500_000));
        let mut f = vec![(D_GPU, gpu), (D_VRAM, vram), (D_VRAM_TOTAL, 12_000_000)];
        if n > 1 {
            f.extend([(D_GPU_PK, gpu + 3000), (D_VRAM_PK, vram + 90_000)]);
        }
        list.push(entry(3, &f));
        pack::encode(&list, true)
    }

    fn bench_mem(id: u32) -> u64 {
        8000 + u64::from(id) * 7919 % 600_000
    }

    /// A rolled-up row of all 130 apps. Half of them are idle: memory that does not move and nothing else.
    /// Of the others, all use CPU, half disk, a quarter network and a few the GPU, each with its peaks.
    /// With `flat` off, every peak is written even where it equals the average, as before the rule in `rollup`.
    fn bench_coarse(g: &mut Lcg, t: i64, n: u32, flat: bool) -> Row {
        use crate::model::{A_DISK_PK, A_GPU_PK, A_NET_PK, A_VRAM_PK};
        use crate::rollup::app_peak;
        let apps: Vec<Entry> = (1..=APPS)
            .map(|id| {
                let idle = id % 2 == 1;
                let mem = bench_mem(id) + if idle { 0 } else { g.next(4000) };
                let mut f = vec![
                    (A_MEM, mem),
                    (A_MEM_PK, mem + if idle { 0 } else { g.next(8000) }),
                    (A_PROCS, 1 + u64::from(id % 4)),
                ];
                if !idle {
                    f.extend([(A_CPU, 1 + g.next(60)), (A_CPU_PK, 10 + g.next(2500))]);
                }
                if id % 4 == 0 {
                    let (r, w) = (g.next(4_000_000), g.next(2_000_000));
                    f.extend([(A_DISK_R, r), (A_DISK_W, w), (A_DISK_PK, r / 3 + w / 5 + 1)]);
                }
                if id % 8 == 0 {
                    let (rx, tx) = (g.next(900_000), g.next(200_000));
                    f.extend([(A_NET_RX, rx), (A_NET_TX, tx), (A_NET_PK, rx / 4 + 1)]);
                }
                if id % 26 == 0 {
                    let vram = 100_000 + g.next(900_000);
                    f.extend([
                        (A_GPU, 1 + g.next(900)),
                        (A_GPU_PK, 100 + g.next(5000)),
                        (A_VRAM, vram),
                        (A_VRAM_PK, vram + g.next(50_000)),
                    ]);
                }
                let mut e = entry(id, &f);
                if flat {
                    for pk in [A_MEM_PK, A_CPU_PK, A_DISK_PK, A_NET_PK, A_GPU_PK, A_VRAM_PK] {
                        let mut without = e;
                        without.mask &= !(1 << pk);
                        if app_peak(&without, pk, n) == app_peak(&e, pk, n) {
                            e = without;
                        }
                    }
                }
                e
            })
            .collect();
        Row {
            t,
            sys: bench_sys(g, n),
            dev: bench_dev(g, u64::from(n)),
            apps: pack::encode(&apps, true),
            by_dev: Vec::new(),
        }
    }

    /// A one-second row: 24 active apps, 3 of them with changed memory, and the full list once a minute.
    fn bench_second(g: &mut Lcg, t: i64) -> Row {
        let full = t % 60 == 0;
        let mut apps: Vec<Entry> = Vec::new();
        if full {
            apps.extend((1..=APPS).map(|id| {
                entry(
                    id,
                    &[(A_MEM, bench_mem(id)), (A_PROCS, 1 + u64::from(id % 4))],
                )
            }));
        }
        for k in 0..24u64 {
            let id = 1 + (g.next(5) + k * 5) as u32;
            let mut f = vec![(A_CPU, 1 + g.next(400))];
            if k % 3 == 0 {
                f.extend([(A_DISK_R, g.next(300_000)), (A_DISK_W, 1 + g.next(90_000))]);
            }
            if k % 4 == 0 {
                f.extend([(A_NET_RX, 1 + g.next(60_000)), (A_NET_TX, 1 + g.next(9000))]);
            }
            if k % 8 == 0 {
                f.push((A_MEM, bench_mem(id) + g.next(9000)));
            }
            if k == 23 {
                f.extend([(A_GPU, 1 + g.next(3000)), (A_VRAM, 300_000 + g.next(9000))]);
            }
            if full {
                let slot = &mut apps[id as usize - 1];
                for (i, v) in f {
                    slot.v[i] = v;
                    slot.mask |= 1 << i;
                }
            } else {
                apps.push(entry(id, &f));
            }
        }
        Row {
            t,
            sys: bench_sys(g, 1),
            dev: bench_dev(g, 1),
            apps: pack::encode(&apps, full),
            by_dev: Vec::new(),
        }
    }

    const MB: f64 = 1e6;

    /// File size in MB after the log is emptied into it.
    fn settled(db: &Db) -> f64 {
        db.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        db.size_bytes() as f64 / MB
    }

    /// Writes `back` seconds of one level up to `now` as fast as the disk takes it. Returns the row count
    /// and the average size of the app list.
    fn bench_fill(
        db: &mut Db,
        g: &mut Lcg,
        level: Level,
        back: i64,
        now: i64,
        flat: bool,
    ) -> (u64, u64) {
        db.conn
            .execute_batch("PRAGMA synchronous=OFF; PRAGMA wal_autocheckpoint=20000;")
            .unwrap();
        let step = level.secs();
        let mut t = now - back;
        let (mut rows, mut bytes, mut count) = (Vec::new(), 0u64, 0u64);
        while t < now {
            rows.push(match level {
                Level::S1 => bench_second(g, t),
                _ => bench_coarse(g, t, step as u32, flat),
            });
            t += step;
            if rows.len() == 4000 || t >= now {
                bytes += rows.iter().map(|r| r.apps.len() as u64).sum::<u64>();
                count += rows.len() as u64;
                db.write_rows(level, &rows).unwrap();
                rows.clear();
            }
        }
        (count, bytes / count)
    }

    /// Bytes this process has written to files so far.
    fn written_bytes() -> u64 {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS,
        };
        let mut c = IO_COUNTERS::default();
        // SAFETY: the pseudo handle of this process is always valid, and `c` is a plain output struct.
        unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut c) }.unwrap();
        c.WriteTransferCount
    }

    /// Drops the file from the system's file cache as far as a normal user can: opening a file without
    /// buffering makes Windows discard its cached pages.
    fn evict(path: &Path) {
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(path)
            .unwrap();
    }

    /// Run with: `cargo test --release --lib bench_page_size -- --ignored --nocapture --test-threads=1`
    ///
    /// For each page size: the size of a year of 5-minute rows, and the bytes written to disk by one hour of
    /// recording as the writer does it (10 rows committed every 10 seconds, one roll a minute, real settings).
    #[test]
    #[ignore = "size and write measurement; run in a release build"]
    fn bench_page_size() {
        for page in [4096, 8192, 16384] {
            let tmp = Temp::new(&format!("page-{page}"));
            let (db, _) = open_paged(&tmp.0, page).unwrap();
            let mut db = db.unwrap();
            let mut g = Lcg(0x2545_F491_4F6C_DD1D);
            bench_fill(&mut db, &mut g, Level::M5, 365 * DAY, T0, true);
            let year = settled(&db);
            db.close_clean();

            let (db, _) = open_paged(&tmp.0, page).unwrap();
            let mut db = db.unwrap();
            let before = written_bytes();
            let mut rows = Vec::new();
            for t in T0..T0 + 3600 {
                rows.push(bench_second(&mut g, t));
                if t % 10 == 9 {
                    db.write_rows(Level::S1, &rows).unwrap();
                    rows.clear();
                }
                if t % 60 == 5 {
                    db.roll_and_prune(t).unwrap();
                }
            }
            let hour = (written_bytes() - before) as f64 / MB;
            assert_eq!(n_of(&db, Level::M1, T0 + 3480), 60);

            // Rows a little larger (every peak written, about 2.2 KB): two of them no longer fit a 4 KB page.
            let tmp = Temp::new(&format!("page-{page}-larger"));
            let (db, _) = open_paged(&tmp.0, page).unwrap();
            let mut db = db.unwrap();
            bench_fill(&mut db, &mut g, Level::M5, 365 * DAY, T0, false);
            println!(
                "{page} byte pages: {year:.1} MB per year of 5-minute rows ({:.1} MB with larger rows), \
                 {hour:.1} MB written per hour of recording",
                settled(&db)
            );
        }
    }

    /// `row` with 6 disks, and with or without what phase 4 adds: temperatures, and energy given out
    /// by the code that does it for real rows.
    fn bench_power_row(g: &mut Lcg, power: &mut Power, row: Row, with: bool) -> Row {
        use crate::model::{D_DISK_ACT, D_DISK_ACT_PK, D_VRAM, D_VRAM_PK, D_VRAM_TOTAL};
        let n = u64::from(row.sys.n);
        let mut dev = Vec::new();
        for id in 1..=7 {
            let mut f = if id < 7 {
                let (r, w, act) = (g.next(2_000_000) * n, g.next(1_000_000) * n, g.next(3000));
                vec![(D_DISK_R, r), (D_DISK_W, w), (D_DISK_ACT, act)]
            } else {
                let vram = 2_000_000 + g.next(500_000);
                vec![
                    (D_GPU, g.next(4000)),
                    (D_VRAM, vram),
                    (D_VRAM_TOTAL, 12_000_000),
                ]
            };
            if n > 1 {
                let (a, b) = (f[0].1, f[2].1);
                f.extend(match id {
                    7 => [(D_GPU_PK, a + 3000), (D_VRAM_PK, f[1].1 + 90_000)],
                    _ => [(D_DISK_PK, a / n * 6), (D_DISK_ACT_PK, b + 4000)],
                });
            }
            if with {
                let temp = 350 + 10 * g.next(4);
                f.push((D_TEMP, temp));
                if n > 1 {
                    f.push((D_TEMP_PK, temp + 10));
                }
            }
            dev.push(entry(id, &f));
        }
        let (full, mut apps) = pack::decode(&row.apps).unwrap();
        let mut sys = row.sys;
        sys.v[S_CPU_TEMP..].fill(None);
        if with {
            let out = Out {
                cpu_temp: Some(600 + g.next(200) as u32),
                e_cpu: Some(800 + g.next(700)),
                e_gpu: Some(300 + g.next(900)),
                idle: (700, 250),
                set: Set {
                    ram: 2,
                    disks: (1..=6).map(|id| (id, Part::Nvme)).collect(),
                    board_w: 25,
                    efficiency: 90,
                    ..Set::default()
                },
                ..Out::default()
            };
            // A row of a minute is as one of its seconds, times 60.
            power.apply(Some(&out), &mut sys, &dev, &mut apps);
            for e in &mut apps {
                e.v[A_ENERGY] *= n;
                e.mask |= u32::from(e.v[A_ENERGY] > 0) << A_ENERGY;
            }
            for i in S_E_CPU..=S_E_LOSS {
                sys.v[i] = sys.v[i].map(|v| v * n);
            }
            if n > 1 {
                sys.v[S_CPU_TEMP + 1] = sys.v[S_CPU_TEMP].map(|v| v + 80);
                sys.v[S_POWER_PK] = Some(2000 + g.next(2000));
            }
        }
        Row {
            sys,
            dev: pack::encode(&dev, true),
            apps: pack::encode(&apps, full),
            ..row
        }
    }

    /// Run with: `cargo test --release --lib bench_power -- --ignored --nocapture --test-threads=1`
    ///
    /// What temperatures and energy cost in the file, and how long a month of cost takes.
    #[test]
    #[ignore = "size and speed measurement; run in a release build"]
    fn bench_power() {
        for (level, secs) in [
            (Level::S1, 3 * DAY),
            (Level::M1, 30 * DAY),
            (Level::M5, 365 * DAY),
        ] {
            for with in [false, true] {
                let tmp = Temp::new(&format!("power-{level:?}-{with}"));
                let mut db = tmp.open().0;
                let empty = settled(&db);
                db.conn.execute_batch("PRAGMA synchronous=OFF").unwrap();
                let (mut g, mut power) = (Lcg(0x2545_F491_4F6C_DD1D), Power::default());
                let step = level.secs();
                let all: Vec<i64> = (0..secs / step).map(|i| T0 - secs + i * step).collect();
                for part in all.chunks(4000) {
                    let rows: Vec<Row> = part
                        .iter()
                        .map(|&t| {
                            let row = match level {
                                Level::S1 => bench_second(&mut g, t),
                                _ => bench_coarse(&mut g, t, step as u32, true),
                            };
                            bench_power_row(&mut g, &mut power, row, with)
                        })
                        .collect();
                    db.write_rows(level, &rows).unwrap();
                }
                println!("{level:?} phase 4 {with}: {:.1} MB", settled(&db) - empty);
                if with && level == Level::M5 {
                    let mut ms = Vec::new();
                    for _ in 0..5 {
                        let t = Instant::now();
                        let c = costs(&db.conn, T0 - 31 * DAY, T0).unwrap();
                        ms.push(t.elapsed().as_secs_f64() * 1e3);
                        assert_eq!(i64::from(c.secs), 31 * DAY);
                    }
                    println!(
                        "cost of 31 days: {ms:.0?} ms, the first one with a cold SQLite cache"
                    );
                    assert!(ms[4] < 150.0);
                }
            }
        }
    }

    /// Run with: `cargo test --release --lib bench_history -- --ignored --nocapture --test-threads=1`
    ///
    /// Builds 3 days of seconds, 30 days of minutes and 1 year of 5-minute rows, then times what the window
    /// asks for. A 10 year graph reads 10 times the index entries of a 1 year graph in key order; it is
    /// measured as 10 passes over the year.
    #[test]
    #[ignore = "speed and size measurement; run in a release build"]
    fn bench_history() {
        let now = T0;
        let year = now - 365 * DAY;

        // Size of the year with every peak written, to compare with the rule that leaves flat peaks out.
        let all_peaks = {
            let tmp = Temp::new("bench-peaks");
            let (mut db, _) = tmp.open();
            let (_, list) = bench_fill(&mut db, &mut Lcg(1), Level::M5, 365 * DAY, now, false);
            (settled(&db), list)
        };

        let tmp = Temp::new("bench");
        let (mut db, _) = tmp.open();
        let mut g = Lcg(0x2545_F491_4F6C_DD1D);
        let started = Instant::now();
        let mut prev = settled(&db);
        let mut m5_list = 0;
        for (level, back) in [
            (Level::M5, 365 * DAY),
            (Level::M1, 30 * DAY),
            (Level::S1, 3 * DAY),
        ] {
            let (count, list) = bench_fill(&mut db, &mut g, level, back, now, true);
            let size = settled(&db);
            println!(
                "{level:?}: {count} rows, {:.1} MB, {:.0} bytes per row in the file, app list {list} bytes",
                size - prev,
                (size - prev) * MB / count as f64
            );
            if level == Level::M5 {
                m5_list = list;
                println!(
                    "  the same year with every peak written: {:.1} MB, app list {} bytes",
                    all_peaks.0, all_peaks.1
                );
            }
            prev = size;
        }
        for id in 1..=APPS {
            db.insert_app(id, &format!(r"C:\Program Files\App {id}\app{id}.exe"), now)
                .unwrap();
        }
        println!(
            "whole file: {prev:.1} MB, built in {:.1} s (app list {m5_list} bytes with flat peaks left out)",
            started.elapsed().as_secs_f64()
        );

        // Measure as the program runs: a new connection with the real settings.
        db.close_clean();
        let once = |name: &str, f: &mut dyn FnMut() -> usize| {
            let at = Instant::now();
            let len = f();
            let ms = at.elapsed().as_secs_f64() * 1000.0;
            println!("{name}: {ms:.1} ms ({len} items)");
        };
        let check = |tmp: &Temp| {
            let conn = Connection::open(tmp.file()).unwrap();
            conn.execute_batch("PRAGMA cache_size=-512").unwrap();
            let ok: String = conn
                .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ok, "ok");
            1
        };
        evict(&tmp.file());
        once("quick_check of the whole file, cold", &mut || check(&tmp));
        once("quick_check of the whole file, warm", &mut || check(&tmp));
        evict(&tmp.file());
        let (mut db, outcome) = tmp.open();
        assert_eq!(outcome, OpenOutcome::Opened);
        let graph =
            |db: &Db, level, from, m, dev| db.graph(level, from, now, 1000, m, dev).unwrap().len();
        once("graph 1 year, M5, CPU, cold", &mut || {
            graph(&db, Level::M5, year, Measure::Cpu, None)
        });
        once("moment M5, cold", &mut || {
            db.moment(Level::M5, now - 200 * DAY)
                .unwrap()
                .unwrap()
                .1
                .len()
        });
        once("rows 1 year, M5 (120 sampled), cold", &mut || {
            db.rows(Level::M5, year, now, 120).unwrap().len()
        });

        let time = |name: &str, f: &mut dyn FnMut() -> usize| {
            let mut best = f64::MAX;
            let mut len = 0;
            for _ in 0..3 {
                let at = Instant::now();
                len = f();
                best = best.min(at.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{name}: {best:.1} ms ({len} items)");
        };
        let ten = |db: &Db, m, dev| -> usize {
            (0..10).map(|_| graph(db, Level::M5, year, m, dev)).sum()
        };
        println!("-- warm, best of 3 --");
        time("bounds", &mut || db.bounds().unwrap().len());
        time("graph 3 hours, S1, CPU", &mut || {
            graph(&db, Level::S1, now - 10_800, Measure::Cpu, None)
        });
        time("graph 30 days, M1, CPU", &mut || {
            graph(&db, Level::M1, now - 30 * DAY, Measure::Cpu, None)
        });
        time("graph 1 year, M5, CPU", &mut || {
            graph(&db, Level::M5, year, Measure::Cpu, None)
        });
        time("graph 1 year, M5, Disk", &mut || {
            graph(&db, Level::M5, year, Measure::Disk, None)
        });
        time("graph 10 years, M5, CPU", &mut || {
            ten(&db, Measure::Cpu, None)
        });
        time("graph 3 hours, S1, one disk", &mut || {
            graph(&db, Level::S1, now - 10_800, Measure::Disk, Some(1))
        });
        time("graph 30 days, M1, one disk", &mut || {
            graph(&db, Level::M1, now - 30 * DAY, Measure::Disk, Some(1))
        });
        time("graph 1 year, M5, one disk", &mut || {
            graph(&db, Level::M5, year, Measure::Disk, Some(1))
        });
        time("graph 1 year, M5, one GPU", &mut || {
            graph(&db, Level::M5, year, Measure::Gpu, Some(3))
        });
        time("graph 10 years, M5, one disk", &mut || {
            ten(&db, Measure::Disk, Some(1))
        });
        time(
            "  1 year of dev lists read from the table instead of the index",
            &mut || {
                let mut stmt = db
                    .conn
                    .prepare("SELECT t,n,dev FROM m5 NOT INDEXED WHERE t>=?1 ORDER BY t")
                    .unwrap();
                let mut rows = stmt.query([year]).unwrap();
                let mut bytes = 0;
                while let Some(r) = rows.next().unwrap() {
                    bytes += blob(r, 2).len();
                }
                bytes
            },
        );
        time("rows 3 hours, S1 (every row)", &mut || {
            db.rows(Level::S1, now - 10_800, now, 120).unwrap().len()
        });
        time("rows 30 days, M1 (120 sampled)", &mut || {
            db.rows(Level::M1, now - 30 * DAY, now, 120).unwrap().len()
        });
        time("rows 1 year, M5 (120 sampled)", &mut || {
            db.rows(Level::M5, year, now, 120).unwrap().len()
        });
        time("moment S1", &mut || {
            db.moment(Level::S1, now - 4000 - 59)
                .unwrap()
                .unwrap()
                .1
                .len()
        });
        time("moment M5", &mut || {
            db.moment(Level::M5, now - 100 * DAY)
                .unwrap()
                .unwrap()
                .1
                .len()
        });

        // The writer once a minute. The data above was written straight into each level, so the first calls
        // roll all of it again; they show what catching up after a long stop costs per call.
        let minute: Vec<Row> = (now..now + 60).map(|t| bench_second(&mut g, t)).collect();
        db.write_rows(Level::S1, &minute).unwrap();
        let (mut calls, mut worst) = (0, 0f64);
        while meta_int(&db.conn, "m1_done").unwrap() != Some(now + 60)
            || meta_int(&db.conn, "m5_done").unwrap() != Some(now)
        {
            let at = Instant::now();
            db.roll_and_prune(now + 65).unwrap();
            worst = worst.max(at.elapsed().as_secs_f64() * 1000.0);
            calls += 1;
        }
        println!("roll_and_prune while catching up: {calls} calls, slowest {worst:.0} ms");
        let minute: Vec<Row> = (now + 60..now + 120)
            .map(|t| bench_second(&mut g, t))
            .collect();
        db.write_rows(Level::S1, &minute).unwrap();
        let at = Instant::now();
        db.roll_and_prune(now + 125).unwrap();
        println!(
            "roll_and_prune, one new minute: {:.2} ms",
            at.elapsed().as_secs_f64() * 1000.0
        );

        // What the index costs: a second copy of it, and one without `dev`.
        let base = settled(&db);
        let cols = SYS_COLS.join(",");
        db.conn
            .execute_batch(&format!("CREATE INDEX x1 ON m5(t,n,{cols},dev)"))
            .unwrap();
        let with_dev = settled(&db) - base;
        db.conn
            .execute_batch(&format!("CREATE INDEX x2 ON m5(t,n,{cols})"))
            .unwrap();
        let without_dev = settled(&db) - base - with_dev;
        println!(
            "index on m5 per year: {with_dev:.1} MB with dev, {without_dev:.1} MB without, so dev costs {:.1} MB",
            with_dev - without_dev
        );
    }

    /// Run with: `cargo test --release --lib bench_by_dev -- --ignored --nocapture --test-threads=1`
    ///
    /// What the use per app and device costs in the file. Reads for 60 seconds how many programs use a disk
    /// here in a second and in a minute, and stores that, each on one to three disks.
    #[test]
    #[ignore = "size and speed measurement; run in a release build"]
    fn bench_by_dev() {
        use crate::sample::nt::{ProcRaw, Snapshot};
        let mut snap = Snapshot::default();
        let sums = |procs: &[ProcRaw]| {
            let mut all: HashMap<String, u64> = HashMap::new();
            for p in procs {
                *all.entry(p.image.clone()).or_default() +=
                    p.read.unwrap_or(0) + p.write.unwrap_or(0);
            }
            all
        };
        let first = sums(snap.take().unwrap());
        let (mut last, mut each) = (first.clone(), 0);
        let grew = |a: &HashMap<String, u64>, b: &HashMap<String, u64>| {
            b.iter().filter(|(k, v)| a.get(*k) != Some(v)).count() as u64
        };
        for _ in 0..60 {
            std::thread::sleep(Duration::from_secs(1));
            let now = sums(snap.take().unwrap());
            each += grew(&last, &now);
            last = now;
        }
        let (second, minute) = (each.div_ceil(60), grew(&first, &last));
        println!("programs that use a disk: {second} in a second, {minute} in a minute");

        let tmp = Temp::new("bench-by-dev");
        let mut db = tmp.open().0;
        db.conn.execute_batch("PRAGMA synchronous=OFF").unwrap();
        let mut g = Lcg(7);
        for (level, secs, apps) in [
            (Level::S1, 3 * DAY, second),
            (Level::M1, 30 * DAY, minute),
            // Not measured: twice as many as in a minute.
            (Level::M5, 365 * DAY, 2 * minute),
        ] {
            let before = settled(&db);
            let step = level.secs();
            {
                let tx = db.conn.transaction().unwrap();
                let sql = format!("INSERT INTO {}_dev VALUES(?1,?2)", level.table());
                let mut stmt = tx.prepare(&sql).unwrap();
                for i in 0..secs / step {
                    let mut all: Vec<DevUse> = (1..=3)
                        .map(|dev| DevUse {
                            dev,
                            secs: step as u32,
                            apps: Vec::new(),
                        })
                        .collect();
                    for app in 0..apps {
                        for d in all.iter_mut().take(1 + (app % 5 / 3) as usize) {
                            let bytes = |g: &mut Lcg| 4096 * g.next(200) * step as u64 / 10;
                            d.apps
                                .push((300 + app as u32, bytes(&mut g), bytes(&mut g)));
                        }
                    }
                    stmt.execute((T0 - secs + i * step, pack::encode_use(&all)))
                        .unwrap();
                }
                drop(stmt);
                tx.commit().unwrap();
            }
            let size = settled(&db) - before;
            println!("{level:?}, {} days: {size:.1} MB", secs / DAY);
        }
        for (level, days) in [(Level::M1, 1), (Level::M1, 30), (Level::M5, 365)] {
            let t = Instant::now();
            let rows = db
                .dev_rows(level, T0 - days * DAY, T0, 2, days * DAY / 60)
                .unwrap();
            println!(
                "list of {days} days: {:?}, {} parts",
                t.elapsed(),
                rows.len()
            );
        }
    }
}
