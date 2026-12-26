//! SQLite storage, recovery, rollup, pruning and range queries. T3.
//!
//! The history cannot be recorded again, so the rules here are about never losing it:
//! - `m1_done` and `m5_done` say "every row of the finer level below this time has been rolled up since it was
//!   last written". Writing a row below a mark lowers the mark in the same transaction, and deleting never
//!   passes a mark that is committed.
//! - A rollup row is never replaced by one that covers less recording.
//! - A damaged file is renamed and kept. It is never deleted, overwritten or written to.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::types::ValueRef;
use rusqlite::{ffi, Connection, ErrorCode, OptionalExtension, Result};

use crate::model::{
    Entry, Level, Measure, Row, SysVals, D_DISK_PK, D_DISK_R, D_DISK_W, D_GPU, D_GPU_PK, NS,
    SYS_COLS,
};
use crate::pack;
use crate::rollup::{dev_peak, reconstruct, rollup};
use crate::ui::graph::Pt;

const FILE: &str = "history.db";
const APP_ID: i64 = 0x5443_4C31;
const VERSION: i64 = 1;
/// Tables and indexes a file of ours must have.
const OBJECTS: i64 = 8;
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
/// Most buckets rolled per level in one call, so catching up after a long stop cannot stall the writer thread.
const ROLL_MAX: usize = 120;
/// Most of a level deleted in one call, counted in seconds from its oldest row: 6 hours of S1, 5 days of M1.
/// A clock that is wrong for a few minutes can therefore cost only the oldest part of a level, not all of it.
const PRUNE_S1: i64 = 21_600;
const PRUNE_M1: i64 = 432_000;
/// Most points or sampled rows one query returns.
const MAX_BUCKETS: i128 = 4096;
/// The longest S1 range `pick_level` asks for.
const MAX_S1_ROWS: i64 = 10_800;
const GIB: u64 = 1 << 30;
/// `meta` keys that are not settings.
const RESERVED: [&str; 4] = ["clean", "m1_done", "m5_done", "recovered_from"];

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
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let kept = set_aside(path, &stamp(now.map_or(0, |d| d.as_secs())))?;
    let Checked::Ready(db, _) = open_file(path, page)? else {
        return Err(io_err("the new history file is not usable"));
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
    let (objects, ours): (i64, Option<i64>) = conn.query_row(
        "SELECT count(*), sum(name IN ('meta','app','device','s1','m1','m5','m1_sys','m5_sys'))
         FROM sqlite_master",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let created = app_id == 0 && version == 0 && objects == 0;
    if !created {
        if app_id != APP_ID {
            return Ok(Checked::Damaged);
        }
        if version > VERSION {
            return Ok(Checked::TooNew(u32::try_from(version).unwrap_or(u32::MAX)));
        }
        if version < 1 || ours != Some(OBJECTS) {
            return Ok(Checked::Damaged);
        }
        // The whole file is read only after an unclean stop (plan Q17).
        if meta_int(&conn, "clean")? != Some(1) {
            let res: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
            if res != "ok" {
                return Ok(Checked::Damaged);
            }
        }
    }
    if created {
        // Only an empty file takes a page size, and only before it switches to the log.
        conn.execute_batch(&format!("PRAGMA page_size={page}"))?;
    }
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-512;",
    )?;
    // The checkpoint limit counts pages, so it follows the page size the file really has.
    let page: u32 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    conn.execute_batch(&format!(
        "PRAGMA wal_autocheckpoint={}",
        CHECKPOINT_BYTES / page.max(512)
    ))?;
    migrate(&conn, version)?;
    set_meta(&conn, "clean", 0)?;
    let path = path.to_path_buf();
    Ok(Checked::Ready(Db { conn, path }, created))
}

/// Brings the schema from version `from` to `VERSION`. Version 0 is a new, empty file.
/// The first real migration must copy the file to `history.v<N>.bak` before it alters anything (plan T3 step 7).
fn migrate(conn: &Connection, from: i64) -> Result<()> {
    match from {
        0 => conn.execute_batch(&schema()),
        _ => Ok(()),
    }
}

fn schema() -> String {
    let level = |t: &str| {
        format!(
            "CREATE TABLE {t}(t INTEGER PRIMARY KEY, n INTEGER NOT NULL, {} INTEGER,
             dev BLOB NOT NULL, apps BLOB NOT NULL);",
            SYS_COLS.join(" INTEGER, ")
        )
    };
    // Everything a graph reads, without the app lists: a year of 5-minute rows is a few MB here and
    // hundreds of MB in the table. S1 is only ever read a few hours at a time and has none.
    let index = |t: &str| {
        format!(
            "CREATE INDEX {t}_sys ON {t}(t,n,{},dev);",
            SYS_COLS.join(",")
        )
    };
    format!(
        "BEGIN;
         CREATE TABLE meta(key TEXT PRIMARY KEY, value) WITHOUT ROWID;
         CREATE TABLE app(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE COLLATE NOCASE, name TEXT,
                          publisher TEXT, file_size INTEGER, file_mtime INTEGER, first_seen INTEGER NOT NULL);
         CREATE TABLE device(id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, key TEXT NOT NULL, name TEXT,
                             UNIQUE(kind,key));
         {} {} {} {} {}
         PRAGMA application_id={APP_ID}; PRAGMA user_version={VERSION};
         COMMIT;",
        level("s1"),
        level("m1"),
        level("m5"),
        index("m1"),
        index("m5")
    )
}

/// Moves a damaged database and its `-wal` and `-shm` files to a name that is not in use and returns the new
/// path of the main file. On an error every file is back under its old name.
fn set_aside(path: &Path, stamp: &str) -> Result<PathBuf> {
    let with = |p: &Path, suffix: &str| {
        let mut s = p.as_os_str().to_owned();
        s.push(suffix);
        PathBuf::from(s)
    };
    // `rename` replaces an existing file on Windows, so a free name is looked for first. An existence check
    // that fails counts as "in use".
    let taken = |p: &Path| p.try_exists().unwrap_or(true);
    let kept = (1..1000)
        .map(|k| {
            let tail = if k == 1 {
                String::new()
            } else {
                format!("-{k}")
            };
            path.with_file_name(format!("history.damaged-{stamp}{tail}.db"))
        })
        .find(|kept| !["", "-wal", "-shm"].iter().any(|s| taken(&with(kept, s))))
        .ok_or_else(|| io_err("no free name for the damaged history file"))?;
    // The main file goes last: if a step fails, the database is still where it was.
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for suffix in ["-wal", "-shm", ""] {
        let (src, dst) = (with(path, suffix), with(&kept, suffix));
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
    Ok(kept)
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

/// What a graph reads from: the index over the system columns and `dev` where the level has one.
fn graph_source(level: Level) -> String {
    match level {
        Level::S1 => "s1".to_owned(),
        _ => format!("{0} INDEXED BY {0}_sys", level.table()),
    }
}

/// Reads a row without trusting the file: a value of the wrong type reads as unknown, never as an error,
/// so one bad row cannot stop a rollup or a query.
fn read_rows(conn: &Connection, level: Level, from: i64, to: i64, limit: i64) -> Result<Vec<Row>> {
    let sql = format!(
        "SELECT {} FROM {} WHERE t>=?1 AND t<?2 ORDER BY t LIMIT ?3",
        cols(),
        level.table()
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
    for row in rows {
        stmt.raw_bind_parameter(1, row.t)?;
        stmt.raw_bind_parameter(2, row.sys.n)?;
        for (i, v) in row.sys.v.iter().enumerate() {
            // SQLite integers are signed.
            stmt.raw_bind_parameter(3 + i, v.map(|v| i64::try_from(v).unwrap_or(i64::MAX)))?;
        }
        stmt.raw_bind_parameter(3 + NS, &row.dev)?;
        stmt.raw_bind_parameter(4 + NS, &row.apps)?;
        stmt.raw_execute()?;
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

/// One stored app: id, path, name, publisher.
pub type AppRow = (u32, String, Option<String>, Option<String>);

impl Db {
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

    pub fn set_app_info(
        &self,
        id: u32,
        name: &str,
        publisher: &str,
        size: u64,
        mtime: i64,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE app SET name=?2, publisher=?3, file_size=?4, file_mtime=?5 WHERE id=?1",
            )?
            .execute((
                id,
                name,
                publisher,
                i64::try_from(size).unwrap_or(i64::MAX),
                mtime,
            ))?;
        Ok(())
    }

    /// ID of the device, added if it is new. The stored name follows the latest one given.
    pub fn device_id(&self, kind: u8, key: &str, name: &str) -> Result<u32> {
        self.conn.query_row(
            "INSERT INTO device(kind,key,name) VALUES(?1,?2,?3)
             ON CONFLICT(kind,key) DO UPDATE SET name=excluded.name RETURNING id",
            (kind, key, name),
            |r| r.get(0),
        )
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
        roll_level(&tx, Level::M1, Level::M5, floor(m1_done.min(limit), 300))?;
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
        ];
        let tx = self.conn.transaction()?;
        for (level, keep, span, done) in marks {
            // No mark means nothing is known to be rolled up, so nothing may go.
            let Some(done) = done else { continue };
            let table = level.table();
            let oldest = tx.query_row(&format!("SELECT min(t) FROM {table}"), [], |r| {
                Ok(int(r, 0))
            })?;
            let Some(oldest) = oldest else { continue };
            let bound = now
                .saturating_sub(keep)
                .min(done)
                .min(oldest.saturating_add(span));
            tx.execute(&format!("DELETE FROM {table} WHERE t<?1"), [bound])?;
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

    /// Disk and Net plot read plus write and received plus sent. `device` reads one entry of the packed `dev` list.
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
        let span = i128::from(to) - i128::from(from);
        if span <= 0 || buckets == 0 {
            return Ok(Vec::new());
        }
        // No more buckets than the range can have rows.
        let secs = i128::from(level.secs());
        let buckets = i128::from(buckets)
            .min((span + secs - 1) / secs)
            .min(MAX_BUCKETS);
        if let (Some(id), Measure::Disk | Measure::Gpu) = (device, measure) {
            return self.graph_device(level, from, to, (span, buckets), measure, id);
        }
        // (value, value weighted for the average, peak)
        let (val, num, peak) = match measure {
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
        };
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
            let (weighted, peak) = if measure == Measure::Disk {
                let v = (e.v[D_DISK_R] + e.v[D_DISK_W]) as f64;
                (v, dev_peak(e, D_DISK_PK, n) as f64)
            } else {
                let v = e.v[D_GPU] as f64;
                (v * f64::from(n), dev_peak(e, D_GPU_PK, n) as f64)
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
                Ok(match r.get_ref(0)? {
                    ValueRef::Text(s) => Some(String::from_utf8_lossy(s).into_owned()),
                    ValueRef::Integer(i) => Some(i.to_string()),
                    ValueRef::Real(f) => Some(f.to_string()),
                    _ => None,
                })
            })
            .optional()?;
        Ok(v.flatten())
    }

    /// The keys the database keeps for itself (`clean`, `m1_done`, `m5_done`, `recovered_from`) are refused:
    /// a wrong rollup mark would let history be deleted before it is rolled up.
    pub fn set_setting(&self, key: &str, v: &str) -> Result<()> {
        if RESERVED.contains(&key) {
            return Err(rusqlite::Error::InvalidParameterName(key.to_owned()));
        }
        set_meta(&self.conn, key, v)
    }

    /// Size of the database file plus its write-ahead log.
    pub fn size_bytes(&self) -> u64 {
        let mut wal = self.path.clone().into_os_string();
        wal.push("-wal");
        [self.path.as_path(), Path::new(&wal)]
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .sum()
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
mod tests {
    use std::collections::BTreeSet;
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Instant;

    use super::*;
    use crate::model::{
        A_CPU, A_CPU_PK, A_DISK_R, A_DISK_W, A_GPU, A_MEM, A_MEM_PK, A_NET_RX, A_NET_TX, A_PROCS,
        A_VRAM, S_CPU, S_CPU_PK, S_DISK_R, S_DISK_W, S_MEM,
    };

    /// A folder under the system temp folder, removed when dropped.
    struct Temp(PathBuf);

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
            .execute_batch("PRAGMA user_version=2")
            .unwrap();
        let before = fs::read(tmp.file()).unwrap();
        let (db, outcome) = open(&tmp.0).unwrap();
        assert!(db.is_none());
        assert_eq!(outcome, OpenOutcome::TooNew(2));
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
        let (db, _) = tmp.open();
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
        db.set_app_info(2, "B", "B Corp", 1234, 77).unwrap();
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
}
