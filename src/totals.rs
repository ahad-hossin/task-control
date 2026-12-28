//! What an app has used since the history began.
//!
//! `app_day` holds the finished days added up, and is made from `m5` alone: a day can be made again at
//! any time. The mark `days_done` says that every day before it is right. Whoever writes an older row
//! lowers it, and what `app_day` has from it on then counts for nothing until it is made again.

use std::collections::HashMap;

use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OptionalExtension, Result};

use crate::model::{Entry, Row, A_CPU, A_DISK_R, A_DISK_W, A_ENERGY, A_NET_RX, A_NET_TX};
use crate::pack;
use crate::rollup::reconstruct;

const DAY: i64 = 86_400;
/// Days added up in one call, so that catching up on a long history does not stall the writer.
const DAYS_A_CALL: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Totals {
    /// Unix seconds. 0: nothing is recorded.
    pub since: i64,
    pub secs: u64,
    /// 0.01% of the PC times seconds.
    pub cpu: u64,
    pub rx: u64,
    pub tx: u64,
    pub read: u64,
    pub write: u64,
    /// 0.1 J.
    pub energy: u64,
}

impl Totals {
    /// Adds what a row of `n` seconds says of the app. `n` is the time it counts as running.
    fn add(&mut self, e: &Entry, n: u64) {
        let v = |i: usize| if e.mask >> i & 1 == 1 { e.v[i] } else { 0 };
        let put = |to: &mut u64, v: u64| *to = to.saturating_add(v);
        put(&mut self.secs, n);
        // An average over the row. The others are what came to it in all.
        put(&mut self.cpu, v(A_CPU).saturating_mul(n));
        put(&mut self.rx, v(A_NET_RX));
        put(&mut self.tx, v(A_NET_TX));
        put(&mut self.read, v(A_DISK_R));
        put(&mut self.write, v(A_DISK_W));
        put(&mut self.energy, v(A_ENERGY));
    }
}

fn mark(c: &Connection) -> Result<Option<i64>> {
    let sql = "SELECT value FROM meta WHERE key='days_done'";
    let v = c.query_row(sql, [], |r| Ok(r.get::<_, i64>(0).ok()));
    Ok(v.optional()?.flatten())
}

/// The rows of `table` from `from` to before `to`: time, seconds and app list. Values of the wrong
/// type are unknown, not an error.
fn rows(
    c: &Connection,
    table: &str,
    from: i64,
    to: i64,
    mut f: impl FnMut(i64, u64, Vec<u8>),
) -> Result<()> {
    let sql = format!("SELECT t,n,apps FROM {table} WHERE t>=?1 AND t<?2 ORDER BY t");
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query((from, to))?;
    while let Some(r) = rows.next()? {
        let (Ok(ValueRef::Integer(t)), Ok(n), Ok(ValueRef::Blob(apps))) =
            (r.get_ref(0), r.get_ref(1), r.get_ref(2))
        else {
            continue;
        };
        let n = match n {
            ValueRef::Integer(n) => u64::try_from(n).unwrap_or(0),
            _ => 0,
        };
        f(t, n, apps.to_vec());
    }
    Ok(())
}

/// Adds up finished days into `app_day`, at most 4 a call. In the transaction of the roll-up.
pub fn fill_days(c: &Connection, m5_done: i64) -> Result<()> {
    let old = mark(c)?;
    let end = m5_done.div_euclid(DAY).saturating_mul(DAY);
    let mut cursor = old.unwrap_or(i64::MIN);
    let mut done = false;
    for _ in 0..DAYS_A_CALL {
        let next: Option<i64> = c
            .prepare_cached("SELECT min(t) FROM m5 WHERE t>=?1 AND t<?2")?
            .query_row((cursor, end), |r| Ok(r.get(0).ok()))?;
        let Some(t) = next else {
            done = true;
            break;
        };
        let day = t.div_euclid(DAY);
        let mut apps: HashMap<u32, Totals> = HashMap::new();
        rows(c, "m5", day * DAY, (day + 1) * DAY, |_, n, list| {
            for e in pack::decode(&list).map_or(Vec::new(), |l| l.1) {
                apps.entry(e.id).or_default().add(&e, n);
            }
        })?;
        // By app, which the key begins with: `day=?1` alone would read the whole table.
        c.prepare_cached("DELETE FROM app_day WHERE app IN (SELECT id FROM app) AND day=?1")?
            .execute([day])?;
        let mut put = c.prepare_cached(
            "INSERT OR REPLACE INTO app_day(app,day,secs,cpu,rx,tx,rd,wr,energy)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?;
        let int = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        for (app, s) in apps {
            put.execute(params![
                app,
                day,
                int(s.secs),
                int(s.cpu),
                int(s.rx),
                int(s.tx),
                int(s.read),
                int(s.write),
                int(s.energy)
            ])?;
        }
        cursor = (day + 1) * DAY;
    }
    // As the marks of the roll-up: it never moves back here, only a write below it lowers it.
    let new = if done { cursor.max(end) } else { cursor };
    if old != Some(new) {
        c.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('days_done',?1)",
            [new],
        )?;
    }
    Ok(())
}

/// The finished days, then what is not added up yet: 5-minute rows from the mark on, and after the
/// last of them the minutes and seconds. Each second counts once, as in `split::costs`.
pub fn read(c: &Connection, app: u32) -> Result<Totals> {
    let mark = mark(c)?;
    // Without a mark nothing in `app_day` holds.
    let before = mark.map_or(i64::MIN, |m| m.div_euclid(DAY));
    let sql = "SELECT min(day),sum(secs),sum(cpu),sum(rx),sum(tx),sum(rd),sum(wr),sum(energy)
               FROM app_day WHERE app=?1 AND day<?2";
    let mut out = c.prepare_cached(sql)?.query_row((app, before), |r| {
        let int = |i| {
            r.get::<_, i64>(i)
                .map_or(0, |v| u64::try_from(v).unwrap_or(0))
        };
        Ok(Totals {
            // Noon, which is that date nearly everywhere.
            since: r.get::<_, i64>(0).map_or(0, |d| d * DAY + DAY / 2),
            secs: int(1),
            cpu: int(2),
            rx: int(3),
            tx: int(4),
            read: int(5),
            write: int(6),
            energy: int(7),
        })
    })?;
    let mut at = mark.unwrap_or(i64::MIN);
    for (table, secs) in [("m5", 300), ("m1", 60), ("s1", 1)] {
        let mut list = Vec::new();
        rows(c, table, at, i64::MAX, |t, n, apps| {
            list.push(Row {
                t,
                apps,
                sys: crate::model::SysVals {
                    n: n as u32,
                    ..Default::default()
                },
                ..Row::default()
            });
        })?;
        // Seconds leave out what has not changed.
        let apps = reconstruct(&list, secs == 1);
        for (row, apps) in list.iter().zip(apps) {
            if let Some(e) = apps.iter().find(|e| e.id == app) {
                if out.since == 0 {
                    out.since = row.t;
                }
                out.add(e, row.sys.n.into());
            }
        }
        if let Some(last) = list.last() {
            at = last.t.saturating_add(secs);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, Db};
    use crate::model::{Level, A_PROCS};
    use crate::recorder::test_dir;

    /// 2026-12-26 00:00:00 UTC.
    const T0: i64 = 1_798_243_200;

    /// A second in which app 7 uses 5% and receives 1000 bytes.
    fn second(t: i64) -> Row {
        let mut e = Entry {
            id: 7,
            ..Entry::default()
        };
        for (i, v) in [(A_CPU, 500), (A_NET_RX, 1000), (A_PROCS, 1)] {
            e.v[i] = v;
            e.mask |= 1 << i;
        }
        let mut row = Row {
            t,
            apps: pack::encode(&[e], true),
            dev: pack::encode(&[], true),
            ..Row::default()
        };
        row.sys.n = 1;
        row
    }

    fn write(db: &mut Db, from: i64, secs: i64) {
        let rows: Vec<Row> = (from..from + secs).map(second).collect();
        db.write_rows(Level::S1, &rows).unwrap();
    }

    fn days(db: &mut Db) -> Vec<(i64, i64, i64)> {
        let mut s = db
            .conn()
            .prepare("SELECT day-?1,secs,rx FROM app_day WHERE app=7 ORDER BY day")
            .unwrap();
        let rows = s.query_map([T0 / DAY], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        rows.unwrap().map(|r| r.unwrap()).collect()
    }

    /// Whatever has been added up, the totals are those of all that was written.
    fn check(db: &mut Db, secs: u64) {
        let t = read(db.conn(), 7).unwrap();
        assert_eq!((t.secs, t.cpu, t.rx), (secs, secs * 500, secs * 1000));
        assert!(t.since >= T0 - DAY && t.since <= T0 + DAY, "{}", t.since);
    }

    #[test]
    fn days_are_added_up_once_whatever_happens() {
        let dir = test_dir("totals");
        let mut db = db::open(&dir).unwrap().0.unwrap();
        assert_eq!(read(db.conn(), 7).unwrap(), Totals::default());
        write(&mut db, T0, 600);
        check(&mut db, 600); // seconds only
        db.roll_and_prune(T0 + 700).unwrap();
        check(&mut db, 600); // in 5-minute rows, the day not over
        assert_eq!(days(&mut db), []);
        write(&mut db, T0 + DAY, 300);
        for _ in 0..2 {
            db.roll_and_prune(T0 + DAY + 400).unwrap();
            assert_eq!(days(&mut db), [(0, 600, 600_000)]);
            check(&mut db, 900);
        }
        // A second that comes late, into a day that was added up.
        write(&mut db, T0 + 900, 300);
        assert_eq!(mark(db.conn()).unwrap(), Some(T0 + DAY));
        check(&mut db, 900); // not yet in a 5-minute row: the day still stands as it was
        db.roll_and_prune(T0 + DAY + 400).unwrap();
        assert_eq!(days(&mut db), [(0, 900, 900_000)]);
        check(&mut db, 1200);
        // The mark back, as after a crash before the days were made or a clock set back: what
        // is there from then on is not counted twice.
        db.conn()
            .execute("UPDATE meta SET value=?1 WHERE key='days_done'", [T0])
            .unwrap();
        check(&mut db, 1200);
        db.conn()
            .execute("DELETE FROM meta WHERE key='days_done'", [])
            .unwrap();
        check(&mut db, 1200);
        fill_days(db.conn(), T0 + DAY + 300).unwrap();
        assert_eq!(days(&mut db), [(0, 900, 900_000)]);
        check(&mut db, 1200);
        // A crash in the transaction leaves the old days and mark.
        let tx = db.conn().unchecked_transaction().unwrap();
        tx.execute("DELETE FROM meta WHERE key='days_done'", [])
            .unwrap();
        fill_days(&tx, T0 + 2 * DAY).unwrap();
        drop(tx);
        assert_eq!(mark(db.conn()).unwrap(), Some(T0 + DAY));
        check(&mut db, 1200);
        db::clear_history(db.conn()).unwrap();
        assert_eq!(read(db.conn(), 7).unwrap(), Totals::default());
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_long_history_is_caught_up_a_few_days_at_a_time() {
        let dir = test_dir("totals-long");
        let mut db = db::open(&dir).unwrap().0.unwrap();
        let rows: Vec<Row> = (0..10).map(|d| second(T0 + d * DAY)).collect();
        db.write_rows(Level::M5, &rows).unwrap();
        for n in [4, 8, 10, 10] {
            fill_days(db.conn(), T0 + 30 * DAY).unwrap();
            assert_eq!(days(&mut db).len(), n);
            check_secs(&mut db, 10);
        }
        assert_eq!(mark(db.conn()).unwrap(), Some(T0 + 30 * DAY));
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn check_secs(db: &mut Db, secs: u64) {
        assert_eq!(read(db.conn(), 7).unwrap().secs, secs);
    }

    /// For H1 to H3 of the plan, on a made-up file.
    #[test]
    #[ignore = "measures, takes a while"]
    fn bench_totals() {
        let dir = test_dir("totals-bench");
        let mut db = db::open(&dir).unwrap().0.unwrap();
        let entries: Vec<Entry> = (0..150)
            .map(|id| {
                let mut e = Entry {
                    id,
                    ..Entry::default()
                };
                for i in [A_CPU, A_NET_RX, A_DISK_R, A_ENERGY, A_PROCS] {
                    e.v[i] = 1234;
                    e.mask |= 1 << i;
                }
                e
            })
            .collect();
        let apps = pack::encode(&entries, true);
        let rows: Vec<Row> = (0..288)
            .map(|i| {
                let mut r = second(T0 + i * 300);
                r.apps = apps.clone();
                r.sys.n = 300;
                r
            })
            .collect();
        db.write_rows(Level::M5, &rows).unwrap();
        for id in 0..150 {
            db.insert_app(id, &format!("C:\\{id}.exe"), T0).unwrap();
        }
        db.conn()
            .execute_batch(&format!(
                "WITH RECURSIVE d(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM d WHERE x<1095),
                 a(y) AS (SELECT 0 UNION ALL SELECT y+1 FROM a WHERE y<149)
                 INSERT INTO app_day SELECT y,{}-x,86000,50000000,9000000,900000,9000000,900000,500000
                 FROM d,a",
                T0 / DAY
            ))
            .unwrap();
        let start = std::time::Instant::now();
        // In one transaction, as the roll-up has it.
        let tx = db.conn().unchecked_transaction().unwrap();
        fill_days(&tx, T0 + DAY).unwrap();
        let filled = start.elapsed();
        tx.commit().unwrap();
        println!(
            "a day of 150 apps: {filled:?}, with the commit {:?}",
            start.elapsed()
        );
        let start = std::time::Instant::now();
        let t = read(db.conn(), 7).unwrap();
        println!("read of 3 years: {:?}, {t:?}", start.elapsed());
        let pages = "SELECT sum(pgsize) FROM dbstat WHERE name='app_day'";
        let size = db.conn().query_row(pages, [], |r| r.get::<_, i64>(0));
        println!("bytes of app_day: {size:?}, file: {}", db.size_bytes());
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
