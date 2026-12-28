//! Storing, merging and reading events. E1. Everything here runs on the writer thread, inside a
//! `recorder::DbJob`, but for `mark_read` and `clear`, which send one.

use std::fmt::Write;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, Result, Row};

use super::{Event, Group, Kind, Who, WINDOWS_FILES};
use crate::apps::{clean, MAX_NAME};
use crate::lang;
use crate::recorder::{Reply, Shared};

/// One event takes repeats for this long.
const DAY: i64 = 86_400;
/// How far the clock may go back between two events that become one.
const CLOCK_BACK: i64 = 60;
/// Characters of one line of `Event::detail`, and bytes of all of it.
const MAX_LINE: usize = 512;
const MAX_DETAIL: usize = 8192;

/// A row of the table `event`. One of a kind this version does not know is left out.
#[derive(Clone, PartialEq, Debug)]
pub struct Stored {
    pub id: i64,
    pub ev: Event,
    pub app: Option<u32>,
    pub read: bool,
}

/// One bucket of the graph with events in it: the newest of them, and how many there are.
#[derive(Clone, PartialEq, Debug)]
pub struct Mark {
    pub t: i64,
    pub id: i64,
    pub kind: Kind,
    pub n: u32,
}

/// The conditions add up. `text` is looked for in the subject, the name of the app, the title of
/// the kind and the detail, without regard to case. `range` is about when the event began: from
/// and up to, but not including.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Filter {
    pub group: Option<Group>,
    pub app: Option<u32>,
    /// Only what has not been read.
    pub unread: bool,
    pub text: String,
    pub range: Option<(i64, i64)>,
}

/// Stores events, merging each with the one it goes on from. All of them or, on an error, none.
/// Call `refresh` once that is committed.
pub fn put(conn: &Connection, evs: &[Event]) -> Result<()> {
    // Inside the transaction of the caller, if there is one.
    let own = conn.is_autocommit();
    let tx = own.then(|| conn.unchecked_transaction()).transpose()?;
    for ev in evs {
        put_one(conn, ev)?;
    }
    tx.map_or(Ok(()), |tx| tx.commit())
}

fn put_one(conn: &Connection, ev: &Event) -> Result<()> {
    let app = match &ev.who {
        Who::Nobody => None,
        Who::App(id) => Some(*id),
        Who::Path(path) => conn
            .prepare_cached("SELECT id FROM app WHERE path=?1")?
            .query_row([path], |r| r.get(0))
            .optional()?,
    };
    let kind = ev.kind as u8;
    let until = ev.until.max(ev.t);
    let detail = cut(&ev.detail);
    let read = ev.kind.quiet();
    let old: Option<(i64, i64, i64)> = conn
        .prepare_cached(
            "SELECT id,t,until FROM event WHERE kind=?1 AND key=?2 AND t<=?3
             ORDER BY t DESC, id DESC LIMIT 1",
        )?
        .query_row((kind, &ev.key, ev.t.saturating_add(CLOCK_BACK)), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let gap = match ev.key.as_str() {
        WINDOWS_FILES => DAY,
        _ => ev.kind.gap(),
    };
    // What only goes on is no repeat, so it may take longer than a day.
    let same = old.filter(|&(_, t, end)| {
        ev.t <= end.saturating_add(gap) && (ev.n == 0 || ev.t <= t.saturating_add(DAY))
    });
    if let Some((id, ..)) = same {
        conn.prepare_cached(
            "UPDATE event SET until=max(until,?2), n=min(n+?3,4294967295), app=coalesce(app,?4),
             detail=CASE ?5 WHEN '' THEN detail ELSE ?5 END, read=CASE ?3 WHEN 0 THEN read ELSE ?6 END
             WHERE id=?1",
        )?
        .execute((id, until, ev.n, app, detail, read))?;
    } else if ev.n > 0 {
        conn.prepare_cached(
            "INSERT INTO event(t,until,kind,app,key,subject,detail,n,read)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?
        .execute((
            ev.t,
            until,
            kind,
            app,
            &ev.key,
            clean(&ev.subject, MAX_NAME),
            detail,
            ev.n,
            read,
        ))?;
    }
    Ok(())
}

/// The lines of `detail`, each safe to show, as far as they fit.
fn cut(detail: &str) -> String {
    let mut out = String::new();
    for line in detail.lines() {
        let line = clean(line, MAX_LINE);
        if out.len() + 1 + line.len() > MAX_DETAIL {
            break;
        }
        if !line.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
    }
    out
}

/// Counts what is unread again and says that events have changed. For the writer thread, after
/// every change that is committed.
pub fn refresh(shared: &Shared, conn: &Connection) -> Result<()> {
    let n = conn
        .prepare_cached("SELECT count(*) FROM event WHERE read=0")?
        .query_row([], |r| r.get(0))?;
    shared.unread.store(n, Relaxed);
    shared.events_gen.fetch_add(1, Relaxed);
    Ok(())
}

const SELECT: &str = "SELECT e.id,e.t,e.until,e.kind,e.app,e.key,e.subject,e.detail,e.n,e.read,
    coalesce(a.name,'') FROM event e LEFT JOIN app a ON a.id=e.app";

/// A row of `SELECT`. `None`: a kind of a later version.
fn stored(r: &Row) -> Result<Option<Stored>> {
    let Some(kind) = kind_of(r, 3)? else {
        return Ok(None);
    };
    let app: Option<u32> = r.get(4)?;
    Ok(Some(Stored {
        id: r.get(0)?,
        ev: Event {
            t: r.get(1)?,
            until: r.get(2)?,
            kind,
            who: app.map_or(Who::Nobody, Who::App),
            key: r.get(5)?,
            subject: r.get(6)?,
            detail: r.get(7)?,
            n: r.get(8)?,
        },
        app,
        read: r.get(9)?,
    }))
}

fn kind_of(r: &Row, i: usize) -> Result<Option<Kind>> {
    let n: i64 = r.get(i)?;
    Ok(u8::try_from(n).ok().and_then(Kind::from_u8))
}

/// Newest first. `before` is time and ID of the last one of the page before.
pub fn page(
    conn: &Connection,
    f: &Filter,
    before: Option<(i64, i64)>,
    limit: u32,
) -> Result<Vec<Stored>> {
    // Only numbers are put into the SQL; the text is compared here, where case is not only ASCII.
    let mut sql = format!("{SELECT} WHERE 1");
    if let Some(group) = f.group {
        let kinds = Kind::ALL.iter().filter(|k| k.group() == group);
        let kinds: Vec<_> = kinds.map(|&k| (k as u8).to_string()).collect();
        // The plus keeps it to the index by time, so a page ends when it is full.
        let _ = write!(sql, " AND +e.kind IN ({})", kinds.join(","));
    }
    if let Some(app) = f.app {
        let _ = write!(sql, " AND e.app={app}");
    }
    if f.unread {
        sql.push_str(" AND e.read=0");
    }
    if let Some((from, to)) = f.range {
        let _ = write!(sql, " AND e.t>={from} AND e.t<{to}");
    }
    if let Some((t, id)) = before {
        let _ = write!(sql, " AND (e.t,e.id)<({t},{id})");
    }
    sql.push_str(" ORDER BY e.t DESC, e.id DESC");
    let text = f.text.trim().to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&text);
    let mut out = Vec::new();
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while out.len() < limit as usize {
        let Some(r) = rows.next()? else { break };
        let Some(s) = stored(r)? else { continue };
        if text.is_empty()
            || has(&s.ev.subject)
            || has(s.ev.kind.title())
            || has(lang::english(|| s.ev.kind.title()))
            || has(r.get_ref(10)?.as_str()?)
            || has(&s.ev.detail)
            // And as they are shown, where that is not English.
            || lang::now() != lang::Lang::English
                && (has(&super::subject(&s))
                    || s.ev.detail.lines().any(|l| has(&super::line(&s.ev, l))))
        {
            out.push(s);
        }
    }
    Ok(out)
}

pub fn one(conn: &Connection, id: i64) -> Result<Option<Stored>> {
    let row = conn
        .prepare_cached(&format!("{SELECT} WHERE e.id=?1"))?
        .query_row([id], stored)
        .optional()?;
    Ok(row.flatten())
}

/// At most one mark for each of `buckets` equal parts of the range, which ends before `to`.
/// Starts, shutdowns and sleep are left out: the gap in the graph shows them.
pub fn marks(conn: &Connection, from: i64, to: i64, buckets: u32) -> Result<Vec<Mark>> {
    let mut out: Vec<Mark> = Vec::new();
    let span = i128::from(to) - i128::from(from);
    if span <= 0 || buckets == 0 {
        return Ok(out);
    }
    let mut last = None;
    let mut stmt = conn.prepare_cached(
        "SELECT t,id,kind FROM event WHERE t>=?1 AND t<?2 ORDER BY t DESC, id DESC",
    )?;
    let mut rows = stmt.query([from, to])?;
    while let Some(r) = rows.next()? {
        let Some(kind) = kind_of(r, 2)?.filter(|k| !k.quiet()) else {
            continue;
        };
        let t: i64 = r.get(0)?;
        let bucket = (i128::from(t) - i128::from(from)) * i128::from(buckets) / span;
        match out.last_mut().filter(|_| last == Some(bucket)) {
            Some(m) => m.n += 1,
            None => out.push(Mark {
                t,
                id: r.get(1)?,
                kind,
                n: 1,
            }),
        }
        last = Some(bucket);
    }
    out.reverse();
    Ok(out)
}

/// One event, or all of them.
pub fn mark_read(shared: &Arc<Shared>, id: Option<i64>) {
    change(shared, move |conn| match id {
        Some(id) => conn.execute("UPDATE event SET read=1 WHERE read=0 AND id=?1", [id]),
        None => conn.execute("UPDATE event SET read=1 WHERE read=0", []),
    });
}

/// Deletes every event. What the detectors saw last stays, so nothing old is reported again.
pub fn clear(shared: &Arc<Shared>) {
    change(shared, |conn| {
        // The numbers begin again, and would lead to others.
        conn.execute("UPDATE alert SET event=NULL", [])?;
        conn.execute("DELETE FROM event", [])
    });
}

fn change(shared: &Arc<Shared>, sql: impl FnOnce(&Connection) -> Result<usize> + Send + 'static) {
    let to = shared.clone();
    shared.write_db(Box::new(move |db| {
        let conn = db.conn();
        if sql(conn)? > 0 {
            refresh(&to, conn)?;
        }
        Ok(Reply::Done)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// The tables of version 2 that are used here.
    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE app(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE COLLATE NOCASE, name TEXT);
             CREATE TABLE event(id INTEGER PRIMARY KEY, t INTEGER NOT NULL, until INTEGER NOT NULL,
                kind INTEGER NOT NULL, app INTEGER, key TEXT NOT NULL, subject TEXT NOT NULL,
                detail TEXT NOT NULL, n INTEGER NOT NULL, read INTEGER NOT NULL);
             CREATE INDEX event_t ON event(t);
             CREATE INDEX event_key ON event(kind,key,t);
             CREATE INDEX event_unread ON event(id) WHERE read=0;",
        )
        .unwrap();
        c
    }

    fn ev(kind: Kind, key: &str, t: i64, until: i64, n: u32) -> Event {
        Event {
            t,
            until,
            kind,
            who: Who::Nobody,
            key: key.into(),
            subject: format!("the {key}"),
            detail: String::new(),
            n,
        }
    }

    fn all(c: &Connection) -> Vec<Stored> {
        page(c, &Filter::default(), None, u32::MAX).unwrap()
    }

    /// (t, until, n) of every row, oldest first.
    fn rows(c: &Connection) -> Vec<(i64, i64, u32)> {
        let rows = all(c).into_iter().rev();
        rows.map(|s| (s.ev.t, s.ev.until, s.ev.n)).collect()
    }

    #[test]
    fn merges_up_to_the_gap() {
        for kind in Kind::ALL {
            let gap = kind.gap();
            let c = db();
            put(&c, &[ev(kind, "k", 1000, 1000, 1)]).unwrap();
            put(&c, &[ev(kind, "k", 1000 + gap, 1000 + gap, 2)]).unwrap();
            // Another key and another kind are other things.
            put(&c, &[ev(kind, "K", 1000, 1000, 1)]).unwrap();
            let next = Kind::from_u8(kind as u8 % 25 + 1).unwrap();
            put(&c, &[ev(next, "k", 1000, 1000, 1)]).unwrap();
            assert_eq!(all(&c).len(), 3, "{kind:?}");
            let first = one(&c, 1).unwrap().unwrap();
            assert_eq!((first.ev.until, first.ev.n), (1000 + gap, 3), "{kind:?}");
            assert_eq!(first.read, kind.quiet());

            let c = db();
            put(&c, &[ev(kind, "k", 1000, 1000, 1)]).unwrap();
            put(&c, &[ev(kind, "k", 1001 + gap, 1001 + gap, 1)]).unwrap();
            assert_eq!(rows(&c).len(), 2, "{kind:?}");
        }
    }

    #[test]
    fn a_day_ends_a_chain() {
        let c = db();
        // A use every five minutes for two days.
        for i in 0..=576 {
            put(&c, &[ev(Kind::Mic, "k", i * 300, i * 300, 1)]).unwrap();
        }
        // 24 hours after the first is still in time.
        assert_eq!(rows(&c), [(0, DAY, 289), (DAY + 300, 2 * DAY, 288)]);
        // What only goes on is no repeat, and takes as long as it takes.
        let c = db();
        put(&c, &[ev(Kind::Slow, "mem", 0, 0, 1)]).unwrap();
        for t in (0..3 * DAY).step_by(60) {
            put(&c, &[ev(Kind::Slow, "mem", t, t, 0)]).unwrap();
        }
        assert_eq!(rows(&c), [(0, 3 * DAY - 60, 1)]);
    }

    #[test]
    fn files_of_windows_are_one_event_a_day() {
        let c = db();
        for t in [0, 40_000, DAY, DAY + 1] {
            put(&c, &[ev(Kind::NewApp, WINDOWS_FILES, t, t, 1)]).unwrap();
        }
        assert_eq!(rows(&c), [(0, DAY, 3), (DAY + 1, DAY + 1, 1)]);
    }

    #[test]
    fn going_on_does_not_make_it_unread() {
        let c = db();
        let mut e = ev(Kind::Camera, "k", 1000, 1000, 1);
        e.detail = "first".into();
        put(&c, std::slice::from_ref(&e)).unwrap();
        c.execute("UPDATE event SET read=1", []).unwrap();
        // Ended after more than the gap: it is found by its beginning.
        put(&c, &[ev(Kind::Camera, "k", 1000, 9000, 0)]).unwrap();
        let s = one(&c, 1).unwrap().unwrap();
        assert_eq!((s.ev.until, s.ev.n, s.read), (9000, 1, true));
        assert_eq!(s.ev.detail, "first");
        e = ev(Kind::Camera, "k", 9100, 9100, 1);
        e.detail = "second".into();
        put(&c, &[e]).unwrap();
        let s = one(&c, 1).unwrap().unwrap();
        assert_eq!((s.ev.until, s.ev.n, s.read), (9100, 2, false));
        assert_eq!(s.ev.detail, "second");
        // An end never moves back, and an end without a beginning is nothing.
        put(&c, &[ev(Kind::Camera, "k", 1000, 1000, 0)]).unwrap();
        put(&c, &[ev(Kind::Camera, "other", 1000, 2000, 0)]).unwrap();
        assert_eq!(rows(&c), [(1000, 9100, 2)]);
    }

    #[test]
    fn a_clock_that_goes_back() {
        let c = db();
        put(&c, &[ev(Kind::Crash, "k", 5000, 5000, 1)]).unwrap();
        put(&c, &[ev(Kind::Crash, "k", 4940, 4940, 1)]).unwrap();
        assert_eq!(rows(&c), [(5000, 5000, 2)]);
        put(&c, &[ev(Kind::Crash, "k", 4939, 4939, 1)]).unwrap();
        assert_eq!(rows(&c), [(4939, 4939, 1), (5000, 5000, 2)]);
        // Extreme times are no reason to fail.
        for t in [i64::MIN, i64::MAX] {
            put(&c, &[ev(Kind::Crash, "k", t, 0, 1)]).unwrap();
        }
        assert_eq!(rows(&c).len(), 4);
    }

    #[test]
    fn one_program_that_crashes_328_times() {
        let c = db();
        let two_weeks: Vec<_> = (0..328)
            .map(|i| i * 14 * DAY / 328)
            .map(|t| ev(Kind::Crash, "c:\\a.exe", t, t, 1))
            .collect();
        put(&c, &two_weeks).unwrap();
        let rows = rows(&c);
        assert!(rows.len() <= 15, "{}", rows.len());
        assert_eq!(rows.iter().map(|r| r.2).sum::<u32>(), 328);
    }

    #[test]
    fn a_path_finds_its_app() {
        let c = db();
        c.execute_batch(r"INSERT INTO app VALUES(7,'C:\Tools\A.exe','Tool A')")
            .unwrap();
        let mut e = ev(Kind::Hang, "k", 1, 1, 1);
        e.who = Who::Path(r"c:\tools\b.exe".into());
        put(&c, std::slice::from_ref(&e)).unwrap();
        assert_eq!(all(&c)[0].ev.who, Who::Nobody);
        // The app is known by the time the event comes again.
        e.who = Who::Path(r"c:\TOOLS\a.exe".into());
        put(&c, &[e]).unwrap();
        let s = one(&c, 1).unwrap().unwrap();
        assert_eq!((s.app, s.ev.who), (Some(7), Who::App(7)));
    }

    #[test]
    fn text_from_outside_is_cut_and_cleaned() {
        let c = db();
        let mut e = ev(Kind::ExtAdded, "k", 1, 1, 1);
        e.subject = "a\u{202E}\n\u{7}b".repeat(200);
        e.detail = format!(
            "Name: \u{1b}[31mx\r\n\n{}",
            "ä".repeat(600).to_string() + "\n"
        )
        .repeat(20);
        put(&c, &[e]).unwrap();
        let s = &all(&c)[0].ev;
        // A space is not left at the end.
        assert_eq!(s.subject.chars().count(), 127);
        assert!(!s.subject.contains(['\u{202E}', '\n', '\u{7}']));
        assert!(s.detail.len() <= MAX_DETAIL);
        assert!(s.detail.starts_with("Name: [31mx\nää"));
        assert!(s.detail.lines().all(|l| l.chars().count() <= MAX_LINE));
    }

    #[test]
    fn all_or_none_and_in_the_transaction_of_the_caller() {
        let c = db();
        c.execute_batch(
            "CREATE TRIGGER t BEFORE INSERT ON event WHEN new.key='bad'
             BEGIN SELECT raise(ABORT,'no'); END",
        )
        .unwrap();
        let evs = ["a", "bad"].map(|k| ev(Kind::Hosts, k, 1, 1, 1));
        assert!(put(&c, &evs).is_err());
        assert!(all(&c).is_empty() && c.is_autocommit());
        let tx = c.unchecked_transaction().unwrap();
        put(&c, &evs[..1]).unwrap();
        assert!(!c.is_autocommit());
        drop(tx);
        assert!(all(&c).is_empty());
    }

    #[test]
    fn a_kind_of_a_later_version_is_left_out() {
        let c = db();
        put(&c, &[ev(Kind::Hosts, "a", 1, 1, 1)]).unwrap();
        c.execute_batch(
            "INSERT INTO event(t,until,kind,key,subject,detail,n,read) VALUES
             (2,2,42,'','','',1,0),(3,3,999,'','','',1,0)",
        )
        .unwrap();
        let first = page(&c, &Filter::default(), None, 1).unwrap();
        assert_eq!(first[0].ev.t, 1);
        assert_eq!(one(&c, 2).unwrap(), None);
        assert_eq!(one(&c, 99).unwrap(), None);
        assert_eq!(marks(&c, 0, 10, 10).unwrap().len(), 1);
    }

    /// `n` events of all kinds, apps and texts, several with the same time.
    fn many(c: &Connection, n: i64) {
        let tx = c.unchecked_transaction().unwrap();
        for i in 1..=60 {
            c.execute(
                "INSERT INTO app VALUES(?1,?2,?3)",
                (i, format!("C:\\Apps\\{i}\\app.exe"), format!("Ägent {i}")),
            )
            .unwrap();
        }
        let mut add = c
            .prepare("INSERT INTO event VALUES(?1,?2,?2,?3,?4,?5,?6,?7,1,?8)")
            .unwrap();
        for i in 0..n {
            let kind = i * 7 % 25 + 1;
            let text = ["50% off", "50 off", "a_b", "aXb", "plain"][i as usize % 5];
            let app = (i % 3 != 0).then_some(i % 60 + 1);
            let detail = format!("Path: C:\\Program Files\\Some Maker\\{i}\\app.exe\nMore: {text}");
            let row = (i + 1, i / 3 * 60, kind, app, format!("key {i}"));
            add.execute((row.0, row.1, row.2, row.3, row.4, text, detail, i % 4 != 0))
                .unwrap();
        }
        drop(add);
        tx.commit().unwrap();
    }

    fn filters() -> Vec<Filter> {
        let f = Filter::default;
        let text = |s: &str| Filter {
            text: s.into(),
            ..f()
        };
        vec![
            f(),
            Filter {
                group: Some(Group::Crashes),
                ..f()
            },
            Filter {
                app: Some(5),
                ..f()
            },
            Filter {
                unread: true,
                ..f()
            },
            text("50%"),
            text("A_B"),
            text(" äGENT 1"),
            text("hosts FILE"),
            text("nowhere"),
            Filter {
                range: Some((600, 6000)),
                ..f()
            },
            Filter {
                group: Some(Group::Startup),
                app: Some(5),
                unread: true,
                text: "app.exe".into(),
                range: Some((0, 60_000)),
            },
        ]
    }

    #[test]
    fn pages_hold_what_the_filter_says() {
        let c = db();
        many(&c, 900);
        let every = all(&c);
        assert_eq!(every.len(), 900);
        let order = |s: &Stored| std::cmp::Reverse((s.ev.t, s.id));
        assert!(every.is_sorted_by_key(order));
        for f in filters() {
            let want: Vec<_> = every
                .iter()
                .filter(|s| f.group.is_none_or(|g| s.ev.kind.group() == g))
                .filter(|s| f.app.is_none() || s.app == f.app)
                .filter(|s| !(f.unread && s.read))
                .filter(|s| f.range.is_none_or(|(a, b)| (a..b).contains(&s.ev.t)))
                .filter(|s| {
                    let name = s.app.map_or(String::new(), |a| format!("Ägent {a}"));
                    let title = s.ev.kind.title();
                    let words = [&s.ev.subject, &s.ev.detail, &name, title].map(str::to_lowercase);
                    words
                        .iter()
                        .any(|w| w.contains(&f.text.trim().to_lowercase()))
                })
                .cloned()
                .collect();
            assert_eq!(want.is_empty(), f.text == "nowhere", "{f:?}");
            // Seven at a time, so that pages end between events of the same time.
            let (mut got, mut before) = (Vec::new(), None);
            loop {
                let next = page(&c, &f, before, 7).unwrap();
                let Some(last) = next.last() else { break };
                before = Some((last.ev.t, last.id));
                got.extend(next);
            }
            assert!(got == want, "{f:?}: {} of {}", got.len(), want.len());
        }
    }

    #[test]
    fn marks_count_and_name_the_newest() {
        let c = db();
        let at = |kind, t: i64| ev(kind, &t.to_string(), t, t, 5);
        put(
            &c,
            &[
                at(Kind::Crash, 99),
                at(Kind::Crash, 100),
                at(Kind::Hosts, 109),
                at(Kind::Sleep, 109),
                at(Kind::Slow, 110),
                at(Kind::Mic, 199),
                at(Kind::Mic, 200),
            ],
        )
        .unwrap();
        let got = marks(&c, 100, 200, 10).unwrap();
        let mark = |t, id, kind, n| Mark { t, id, kind, n };
        let want = [
            mark(109, 3, Kind::Hosts, 2),
            mark(110, 5, Kind::Slow, 1),
            mark(199, 6, Kind::Mic, 1),
        ];
        assert_eq!(got, want);
        for (from, to, buckets) in [(200, 100, 10), (100, 100, 10), (100, 200, 0)] {
            assert!(marks(&c, from, to, buckets).unwrap().is_empty());
        }
        assert_eq!(marks(&c, i64::MIN, i64::MAX, 1).unwrap()[0].n, 6);
        assert_eq!(marks(&c, 0, 200, u32::MAX).unwrap().len(), 5);
    }

    /// Times on a file with the settings of the real one. Release build:
    /// `cargo test --release --lib events_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn events_speed() {
        for count in [5_000, 100_000] {
            let name = format!("events{count}");
            let (shared, dir, thread) = crate::events::test_writer(&name);
            crate::events::on_db(&shared, move |c| {
                // `many` fills in its own columns of `app`.
                c.execute_batch(
                    "CREATE TEMP TABLE app(id INTEGER PRIMARY KEY, path TEXT, name TEXT)",
                )
                .unwrap();
                many(c, count);
                c.execute_batch(
                    "INSERT INTO main.app(id,path,name,first_seen) SELECT id,path,name,0 FROM temp.app;
                     DROP TABLE temp.app",
                )
                .unwrap();
                let ms = |begun: Instant| begun.elapsed().as_secs_f64() * 1000.0;
                let best = |f: &dyn Fn()| {
                    let one = || {
                        let begun = Instant::now();
                        f();
                        ms(begun)
                    };
                    (0..5).map(|_| one()).fold(f64::MAX, f64::min)
                };
                println!("{count} events");
                for f in filters() {
                    let first = best(&|| drop(page(c, &f, None, 200).unwrap()));
                    let whole = best(&|| drop(page(c, &f, None, u32::MAX).unwrap()));
                    println!("  page of 200: {first:.2} ms, all: {whole:.2} ms, {f:?}");
                    assert!(count > 5_000 || whole < 20.0);
                }
                let end = count / 3 * 60 + 1;
                println!("  marks, all: {:.2} ms", best(&|| drop(marks(c, 0, end, 60).unwrap())));
                let hour = best(&|| drop(marks(c, end - 3600, end, 60).unwrap()));
                println!("  marks, an hour: {hour:.3} ms");
                let begun = Instant::now();
                for i in 0..200 {
                    put(c, &[ev(Kind::Crash, &format!("new {i}"), end + i, end, 1)]).unwrap();
                }
                println!("  put, new: {:.3} ms each", ms(begun) / 200.0);
                let begun = Instant::now();
                for i in 0..200 {
                    put(c, &[ev(Kind::Crash, "new 0", end + i, end + i, 1)]).unwrap();
                }
                println!("  put, merged: {:.3} ms each", ms(begun) / 200.0);
                let evs: Vec<_> = (0..500)
                    .map(|i| ev(Kind::Crash, &format!("lot {i}"), end, end, 1))
                    .collect();
                let begun = Instant::now();
                put(c, &evs).unwrap();
                println!("  put, 500 in one call: {:.2} ms", ms(begun));
                let shared = Shared::new(None);
                let count = best(&|| refresh(&shared, c).unwrap());
                println!("  refresh: {count:.3} ms");
            })
            .unwrap();
            let stop = crate::recorder::WriterMsg::Stop;
            shared.writer.get().unwrap().send(stop).unwrap();
            thread.join().unwrap();
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
