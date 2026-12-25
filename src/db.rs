//! SQLite storage, recovery, rollup, pruning and range queries. T3.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, Result};

use crate::model::{Entry, Level, Measure, Row};
use crate::ui::graph::Pt;

pub struct Db {
    conn: Connection,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OpenOutcome {
    Opened,
    Created,
    Recovered { kept: PathBuf },
    TooNew(u32),
}

/// Opens `history.db` in `dir`. The database is `None` only for `TooNew`.
pub fn open(_dir: &Path) -> Result<(Option<Db>, OpenOutcome)> {
    todo!()
}

/// One stored app: id, path, name, publisher.
pub type AppRow = (u32, String, Option<String>, Option<String>);

impl Db {
    pub fn load_apps(&self) -> Result<Vec<AppRow>> {
        todo!()
    }

    pub fn insert_app(&self, _id: u32, _path: &str, _now: i64) -> Result<()> {
        todo!()
    }

    pub fn set_app_info(
        &self,
        _id: u32,
        _name: &str,
        _publisher: &str,
        _size: u64,
        _mtime: i64,
    ) -> Result<()> {
        todo!()
    }

    pub fn device_id(&self, _kind: u8, _key: &str, _name: &str) -> Result<u32> {
        todo!()
    }

    /// One transaction, INSERT OR REPLACE.
    pub fn write_rows(&mut self, _level: Level, _rows: &[Row]) -> Result<()> {
        todo!()
    }

    pub fn roll_and_prune(&mut self, _now: i64) -> Result<()> {
        todo!()
    }

    /// Oldest and newest `t` per level, in `Level` order.
    pub fn bounds(&self) -> Result<[Option<(i64, i64)>; 3]> {
        todo!()
    }

    /// Disk and Net plot read plus write and received plus sent. `device` reads one entry of the packed `dev` list.
    pub fn graph(
        &self,
        _level: Level,
        _from: i64,
        _to: i64,
        _buckets: u32,
        _measure: Measure,
        _device: Option<u32>,
    ) -> Result<Vec<Pt>> {
        todo!()
    }

    pub fn rows(&self, _level: Level, _from: i64, _to: i64, _max_rows: u32) -> Result<Vec<Row>> {
        todo!()
    }

    pub fn moment(&self, _level: Level, _t: i64) -> Result<Option<(Row, Vec<Entry>)>> {
        todo!()
    }

    pub fn get_setting(&self, _key: &str) -> Result<Option<String>> {
        todo!()
    }

    pub fn set_setting(&self, _key: &str, _v: &str) -> Result<()> {
        todo!()
    }

    pub fn size_bytes(&self) -> u64 {
        todo!()
    }

    pub fn close_clean(self) {
        todo!()
    }

    /// SQLITE_CORRUPT or SQLITE_NOTADB.
    pub fn is_corruption(_e: &rusqlite::Error) -> bool {
        todo!()
    }
}

/// `oldest` is the oldest stored `t` per level, in `Level` order.
pub fn pick_level(_from: i64, _to: i64, _oldest: [Option<i64>; 3]) -> Level {
    todo!()
}

/// Stop below 1 GiB free, resume at 1.1 GiB or more.
pub fn disk_ok(_free_bytes: u64, _was_ok: bool) -> bool {
    todo!()
}
