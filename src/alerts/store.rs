//! The table `alert`. Everything here runs on the writer thread.
//!
//! One alert for each cause and key: what comes again raises its count. What the user called normal
//! is remembered as the row itself, which is therefore never deleted, only no longer listed.

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension, Result, Row};

use super::text::{BESIDE, LASTING};
use super::{refresh, Act, Alert, Cause, Quiet, DAY};
use crate::ai::{FlagState, Level};
use crate::apps::{clean, MAX_NAME};
use crate::events::Kind;
use crate::recorder::Shared;

/// New alerts in 24 hours, but for those in `Cause::always`.
const PER_DAY: i64 = 5;
/// The same for all of them together: a program could open a new file that hangs every minute.
const ALL_PER_DAY: i64 = 25;
/// Days an alert is listed after it was decided.
const LISTED: i64 = 30 * DAY;
/// What went away by itself and comes back within this time is the same alert. A game that stutters
/// is not told again for as long after an "OK".
const SAME: i64 = 7 * DAY;
/// A window that hung for less than this and answers again leaves no trace.
const SHORT_HANG: i64 = 60;
const MAX_FACTS: usize = 12;
const MAX_FACT: usize = 512;
const MAX_PATH: usize = 2048;

const WAITING: i64 = FlagState::Waiting as i64;
const LATER: i64 = FlagState::Later as i64;
const KEPT: i64 = FlagState::Kept as i64;
const ACTED: i64 = FlagState::Acted as i64;

/// Something that was found, before it is an alert.
#[derive(Clone, Debug)]
pub(super) struct Found {
    pub cause: Cause,
    /// What makes two of one cause the same.
    pub key: String,
    pub level: Level,
    pub app: Option<u32>,
    pub event: Option<i64>,
    pub name: String,
    pub path: Option<String>,
    pub sha256: Option<[u8; 32]>,
    pub first: i64,
    pub last: i64,
    /// How often it happened. 0: what is known goes on or is over, and without it nothing is stored.
    pub n: u32,
    pub live: bool,
    pub value: Option<u64>,
    pub usual: Option<u64>,
    pub facts: Vec<(String, String)>,
}

impl Found {
    pub(super) fn new(cause: Cause, key: &str, name: &str, t: i64) -> Found {
        Found {
            cause,
            key: key.to_lowercase(),
            level: Level::Look,
            app: None,
            event: None,
            name: name.into(),
            path: None,
            sha256: None,
            first: t,
            last: t,
            n: 1,
            live: false,
            value: None,
            usual: None,
            facts: Vec::new(),
        }
    }

    pub(super) fn fact(&mut self, name: &str, text: impl Into<String>) {
        self.facts.push((name.into(), text.into()));
    }

    /// Of a game that stuttered: something was busy at the same time.
    fn named(&self) -> bool {
        self.has(BESIDE)
    }

    fn has(&self, fact: &str) -> bool {
        self.facts.iter().any(|(name, _)| name == fact)
    }
}

impl Cause {
    /// Told however many others there are.
    fn always(self) -> bool {
        matches!(self, Cause::Hot | Cause::DiskHealth | Cause::NotResponding)
    }

    /// It ends by itself, and then waits for nobody.
    fn passes(self) -> bool {
        matches!(
            self,
            Cause::NotResponding
                | Cause::Cpu
                | Cause::Memory
                | Cause::Disk
                | Cause::Upload
                | Cause::Hot
                | Cause::DiskFull
        )
    }

    /// Whether "It is normal" holds for the next time too. These may be put aside, but the next time
    /// is another matter.
    fn remembered(self) -> bool {
        !matches!(self, Cause::Restarted | Cause::DiskHealth | Cause::DiskFull)
    }
}

/// Stores these and says so. An error is only that nothing is told.
pub(super) fn put(shared: &Arc<Shared>, db: &Connection, all: &[Found], now: i64) -> Result<()> {
    if all.is_empty() {
        return Ok(());
    }
    let tx = db.unchecked_transaction()?;
    for f in all {
        put_one(db, f, now)?;
    }
    tx.commit()?;
    refresh(shared, db)
}

struct Known {
    id: i64,
    state: i64,
    level: i64,
    live: bool,
    first: i64,
    last: i64,
    count: i64,
    decided: Option<i64>,
    done: Option<i64>,
}

/// The ID, if it is a new alert.
pub(super) fn put_one(db: &Connection, f: &Found, now: i64) -> Result<Option<i64>> {
    let cause = f.cause as i64;
    let mut f = f.clone();
    if let (Cause::Unsafe, None, Some(app)) = (f.cause, f.sha256, f.app) {
        // As the history knows the file, or "Keep" could not be remembered.
        let sql = "SELECT sha256 FROM app WHERE id=?1";
        let known = db.query_row(sql, [app], |r| r.get(0)).optional()?;
        f.sha256 = known.flatten();
    }
    let f = &f;
    if f.n > 0 && f.cause.remembered() && normal(db, f)? {
        return Ok(None);
    }
    let known: Option<Known> = db
        .prepare_cached(
            "SELECT id,state,level,live,first,last,count,decided,done FROM alert WHERE cause=?1 AND key=?2
             ORDER BY id DESC LIMIT 1",
        )?
        .query_row((cause, &f.key), |r| {
            Ok(Known {
                id: r.get(0)?,
                state: r.get(1)?,
                level: r.get(2)?,
                live: r.get(3)?,
                first: r.get(4)?,
                last: r.get(5)?,
                count: r.get(6)?,
                decided: r.get(7)?,
                done: r.get(8)?,
            })
        })
        .optional()?;
    let recent = known.as_ref().filter(|k| k.state == ACTED);
    let recent = recent.and_then(|k| k.decided);
    let recent = recent.is_some_and(|t| (now - t).abs() < SAME);
    if f.cause == Cause::Stutter && recent && !names_first(db, f)? {
        return Ok(None);
    }
    let level = f.level as i64;
    if f.n == 0 {
        let Some(k) = known.filter(|k| k.live) else {
            return Ok(None);
        };
        let short = f.cause == Cause::NotResponding && f.last - k.first < SHORT_HANG;
        if short && !f.live && k.state == WAITING && k.count == 1 {
            db.execute("DELETE FROM alert WHERE id=?1", [k.id])?;
            return Ok(None);
        }
        // Worse than what the user has seen: it is asked again.
        let worse = level > k.level && k.state != KEPT;
        let state = if worse { WAITING } else { k.state };
        db.prepare_cached(
            "UPDATE alert SET last=?2, live=?3, value=coalesce(?4,value), usual=coalesce(?5,usual),
             facts=CASE ?6 WHEN '' THEN facts ELSE ?6 END, level=max(level,?7), state=?8,
             decided=CASE ?8 WHEN 0 THEN NULL ELSE decided END WHERE id=?1",
        )?
        .execute(params![
            k.id,
            f.last.max(k.first),
            f.live,
            f.value.map(int),
            f.usual.map(int),
            facts_text(&f.facts),
            level,
            state
        ])?;
        return Ok(None);
    }
    let again = known.filter(|k| {
        let open = k.state == WAITING || k.state == LATER;
        let left = k.state == ACTED && k.done.is_none() && (f.last - k.last).abs() < SAME;
        open || left
    });
    if let Some(k) = again {
        if f.cause == Cause::Stutter && !f.named() {
            // It says what was busy in a play before, which is worth more than that nothing was now.
            let kept = db.execute(
                "UPDATE alert SET last=max(first,?2), count=min(count+?3,4294967295)
                 WHERE id=?1 AND (instr(facts,?4)>0 OR (?5 AND instr(facts,?6)>0))",
                params![
                    k.id,
                    f.last,
                    f.n,
                    format!("{BESIDE}: "),
                    !f.has(LASTING),
                    format!("{LASTING}: ")
                ],
            )?;
            if kept > 0 {
                return Ok(None);
            }
        }
        let state = if k.state == LATER { LATER } else { WAITING };
        db.prepare_cached(
            "UPDATE alert SET last=max(first,?2), count=min(count+?3,4294967295), live=?4, value=?5,
             usual=?6, facts=?7, level=max(level,?8), app=coalesce(?9,app), event=coalesce(?10,event),
             sha256=coalesce(?11,sha256), state=?12, decided=CASE ?12 WHEN 0 THEN NULL ELSE decided END
             WHERE id=?1",
        )?
        .execute(params![
            k.id,
            f.last,
            f.n,
            f.live,
            f.value.map(int),
            f.usual.map(int),
            facts_text(&f.facts),
            level,
            f.app,
            f.event,
            f.sha256,
            state
        ])?;
        return Ok(None);
    }
    if !room(db, f, now)? {
        return Ok(None);
    }
    db.prepare_cached(
        "INSERT INTO alert(cause,key,level,app,event,name,path,sha256,first,last,count,live,value,usual,
                           facts,state)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,0)",
    )?
    .execute(params![
        cause,
        f.key,
        level,
        f.app,
        f.event,
        clean(&f.name, MAX_NAME),
        f.path.as_ref().filter(|p| p.len() <= MAX_PATH),
        f.sha256,
        f.first,
        f.last.max(f.first),
        f.n,
        f.live,
        f.value.map(int),
        f.usual.map(int),
        facts_text(&f.facts)
    ])?;
    Ok(Some(db.last_insert_rowid()))
}

fn int(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// The user has said that this is normal, or that it stays: for what is unsafe, of this very file.
fn normal(db: &Connection, f: &Found) -> Result<bool> {
    let file = f.cause == Cause::Unsafe && f.path.is_some();
    db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM alert WHERE cause=?1 AND key=?2 AND state=?3
         AND (NOT ?4 OR sha256=?5))",
    )?
    .query_row(params![f.cause as i64, f.key, KEPT, file, f.sha256], |r| {
        r.get(0)
    })
}

/// What was busy at the same time is known now, and it never was for this one.
fn names_first(db: &Connection, f: &Found) -> Result<bool> {
    if !f.named() {
        return Ok(false);
    }
    db.prepare_cached(
        "SELECT NOT EXISTS(SELECT 1 FROM alert WHERE cause=?1 AND key=?2 AND instr(facts,?3)>0)",
    )?
    .query_row((f.cause as i64, &f.key, format!("{BESIDE}: ")), |r| {
        r.get(0)
    })
}

/// Whether one more may be told today. One that is more serious takes the place of a lesser one
/// that nobody has decided yet.
fn room(db: &Connection, f: &Found, now: i64) -> Result<bool> {
    let always = Cause::ALL.iter().filter(|c| c.always());
    let always: Vec<_> = always.map(|&c| (c as i64).to_string()).collect();
    // lang: no
    let limited = format!("cause NOT IN ({})", always.join(","));
    // `first` is when it began, so what was found together after a night counts together.
    let today = "first>?1-86400 AND first<=?1";
    let count = |only: &str| {
        let sql = format!("SELECT count(*) FROM alert WHERE {today} AND {only}");
        db.query_row(&sql, [now], |r| r.get::<_, i64>(0))
    };
    if f.cause.always() {
        return Ok(count("1")? < ALL_PER_DAY);
    }
    if count(&limited)? < PER_DAY {
        return Ok(true);
    }
    let gone = db.execute(
        &format!(
            "DELETE FROM alert WHERE id=(SELECT id FROM alert WHERE {today} AND {limited}
             AND state=0 AND level<?2 ORDER BY level, last LIMIT 1)"
        ),
        [now, f.level as i64],
    )?;
    Ok(gone > 0)
}

/// As lines `Name: text`, each safe to show.
fn facts_text(facts: &[(String, String)]) -> String {
    let lines = facts.iter().take(MAX_FACTS).map(|(name, text)| {
        let text = clean(text, MAX_FACT);
        format!("{name}: {text}")
    });
    lines.collect::<Vec<_>>().join("\n")
}

const SELECT: &str = "SELECT id,cause,level,app,event,name,path,first,last,count,live,value,usual,
    facts,state,decided,done FROM alert";

/// `None` for a row that cannot be read, or of a later version.
fn read(r: &Row) -> Option<Alert> {
    let int = |i: usize| r.get::<_, Option<i64>>(i).ok().flatten();
    let index = |i: usize| usize::try_from(int(i)?).ok();
    let text = |i: usize| r.get::<_, Option<String>>(i).ok().flatten();
    let size = |i: usize| int(i).and_then(|v| u64::try_from(v).ok());
    let facts = text(13)?;
    let facts = facts.lines().filter_map(|l| l.split_once(": "));
    Some(Alert {
        id: int(0)?,
        cause: Cause::from_i64(int(1)?)?,
        level: *Level::ALL.get(index(2)?)?,
        app: int(3).and_then(|n| u32::try_from(n).ok()),
        event: int(4),
        name: text(5)?,
        path: text(6),
        first: int(7)?,
        last: int(8)?,
        count: u32::try_from(int(9)?).ok()?,
        live: int(10)? != 0,
        value: size(11),
        usual: size(12),
        facts: facts.map(|(n, t)| (n.into(), t.into())).collect(),
        state: *FlagState::ALL.get(index(14)?)?,
        decided: int(15),
        done: index(16).and_then(|n| Act::ALL.get(n).copied()),
    })
}

pub(super) fn list(db: &Connection, now: i64) -> Result<Vec<Alert>> {
    let mut stmt = db.prepare_cached(&format!(
        "{SELECT} WHERE state<=?1 OR decided>?2
         ORDER BY CASE state WHEN 0 THEN 0 WHEN ?1 THEN 1 ELSE 2 END, last DESC, id DESC"
    ))?;
    let mut rows = stmt.query([LATER, now - LISTED])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.extend(read(r));
    }
    Ok(out)
}

pub(super) fn count_waiting(db: &Connection) -> Result<u32> {
    db.prepare_cached("SELECT count(*) FROM alert WHERE state=0")?
        .query_row([], |r| r.get(0))
}

pub(super) fn decide(
    db: &Connection,
    id: i64,
    state: FlagState,
    done: Option<Act>,
    now: i64,
) -> Result<()> {
    // Waiting again is not decided. An alert that is acted on says how, or it would count as one
    // that went away by itself.
    let decided = (state != FlagState::Waiting).then_some(now);
    let done = match (state, done) {
        (FlagState::Acted, None) => Some(Act::Details),
        (FlagState::Waiting, _) => None,
        (_, done) => done,
    };
    db.execute(
        "UPDATE alert SET state=?2, decided=?3, done=?4 WHERE id=?1",
        params![id, state as i64, decided, done.map(|d| d as i64)],
    )?;
    Ok(())
}

/// Lets go of what is over for a day, and of what was decided long ago. True if anything changed.
pub(super) fn tidy(db: &Connection, now: i64) -> Result<bool> {
    let passing = Cause::ALL.iter().filter(|c| c.passes());
    let passing: Vec<_> = passing.map(|&c| (c as i64).to_string()).collect();
    // `abs`: the clock may have been wrong.
    let over = db.execute(
        &format!(
            "UPDATE alert SET state={ACTED}, decided=last WHERE state=0 AND live=0
             AND abs(?1-last)>{DAY} AND cause IN ({})",
            passing.join(",")
        ),
        [now],
    )?;
    let old = db.execute(
        "DELETE FROM alert WHERE state=?1 AND decided<=?2",
        [ACTED, now - LISTED],
    )?;
    Ok(over + old > 0)
}

/// Brings a file that has just become ready in line with this run, in which nothing goes on yet.
/// A disk that is full stays so: that is looked at once an hour.
pub(crate) fn adopt(shared: &Shared, db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE alert SET live=0 WHERE live<>0 AND cause<>?1",
        [Cause::DiskFull as i64],
    )?;
    tidy(db, super::unix_now())?;
    refresh(shared, db)
}

pub(super) fn quiet(db: &Connection, now: i64) -> Result<Quiet> {
    let since: Option<i64> = db.query_row(
        "SELECT min(t) FROM m5 WHERE t>=?1",
        [now - super::rules::DAYS * DAY],
        |r| r.get(0),
    )?;
    let apps = db.query_row(
        "SELECT count(*) FROM app WHERE last_seen>=?1",
        [since.unwrap_or(i64::MAX)],
        |r| r.get(0),
    )?;
    let events = |kind: Kind| {
        db.query_row(
            "SELECT min(ifnull(sum(n),0),4294967295) FROM event WHERE t>?1 AND t<=?2 AND kind=?3",
            [now - 7 * DAY, now, kind as i64],
            |r| r.get(0),
        )
    };
    Ok(Quiet {
        since,
        apps,
        crashes: events(Kind::Crash)?,
        hangs: events(Kind::Hang)?,
        restarts: events(Kind::Unexpected)?,
        decided: db.query_row(
            "SELECT count(*) FROM alert WHERE state>=?1 AND decided>?2",
            [KEPT, now - LISTED],
            |r| r.get(0),
        )?,
    })
}
