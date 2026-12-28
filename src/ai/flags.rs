//! The stored flags. T1.
//!
//! Deciding about one is in `decide`. A stored row that cannot be read is left out: nothing here
//! may panic.

use rusqlite::{params, Connection, Row};

use crate::ai::{About, Flag, FlagState, Level, NewFlag, Subject, Suggest};
use crate::apps::clean;

/// New flags one client may make in an hour, and flags that may wait for the user.
const PER_HOUR: i64 = 5;
const WAITING: u32 = 20;
/// Longest texts, in characters.
const NAME: usize = 200;
const REASON: usize = 600;
const LINES: usize = 5;
const LINE: usize = 200;

/// Why a flag was not stored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum No {
    Kept,
    Waiting,
    Limit,
}

pub fn add(
    db: &Connection,
    client: i64,
    flag: &NewFlag,
    subject: &Subject,
    now: i64,
) -> rusqlite::Result<Result<i64, No>> {
    let (kind, about) = match &flag.about {
        About::App(id) => (0, id.to_string()),
        About::Startup(id) => (1, id.clone()),
        About::Service(id) => (2, id.clone()),
        About::Driver(id) => (3, id.clone()),
        About::Event(id) => (4, id.to_string()),
    };
    // A decision holds only for what was judged: `key` has all of it but the file. When a file
    // cannot be read, now or then, nobody knows whether it is the same: better twice than never.
    let (kept, open): (bool, bool) = db.query_row(
        "SELECT ifnull(max(state=?4 AND ?7), 0), ifnull(max(state=?5 OR (state=?6 AND ?7)), 0)
         FROM flag WHERE kind=?1 AND key=?2 AND sha256 IS ?3",
        params![
            kind,
            subject.key,
            subject.sha256,
            FlagState::Kept as u8,
            FlagState::Waiting as u8,
            FlagState::Later as u8,
            subject.path.is_none() || subject.sha256.is_some()
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if kept {
        return Ok(Err(No::Kept));
    }
    if open {
        return Ok(Err(No::Waiting));
    }
    let hour: i64 = db.query_row(
        "SELECT count(*) FROM flag WHERE client=?1 AND made>?2-3600 AND made<=?2",
        [client, now],
        |r| r.get(0),
    )?;
    if hour >= PER_HOUR || count_waiting(db)? >= WAITING {
        return Ok(Err(No::Limit));
    }
    let evidence: Vec<String> = flag
        .evidence
        .iter()
        .map(|line| clean(line, LINE))
        .filter(|line| !line.is_empty())
        .take(LINES)
        .collect();
    db.execute(
        "INSERT INTO flag(client,made,kind,key,about,app,subject,path,sha256,level,reason,evidence,suggest,state)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            client,
            now,
            kind,
            subject.key,
            about,
            subject.app,
            clean(&subject.name, NAME),
            subject.path,
            subject.sha256,
            flag.level as u8,
            clean(&flag.reason, REASON),
            evidence.join("\n"),
            flag.suggest as u8,
            FlagState::Waiting as u8
        ],
    )?;
    Ok(Ok(db.last_insert_rowid()))
}

/// All flags, the oldest first.
pub fn list(db: &Connection) -> rusqlite::Result<Vec<Flag>> {
    let mut stmt = db.prepare(
        "SELECT id,client,made,kind,key,about,app,subject,path,sha256,level,reason,evidence,suggest,
                state,decided,verb FROM flag ORDER BY id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.extend(read(row));
    }
    Ok(out)
}

fn read(r: &Row) -> Option<Flag> {
    let text = |i: usize| r.get::<_, Option<String>>(i).ok().flatten();
    let int = |i: usize| r.get::<_, Option<i64>>(i).ok().flatten();
    let index = |i: usize| usize::try_from(int(i)?).ok();
    let id_text = text(5)?;
    let about = match int(3)? {
        0 => About::App(id_text.parse().ok()?),
        1 => About::Startup(id_text),
        2 => About::Service(id_text),
        3 => About::Driver(id_text),
        4 => About::Event(id_text.parse().ok()?),
        _ => return None,
    };
    Some(Flag {
        id: int(0)?,
        client: int(1)?,
        made: int(2)?,
        about,
        subject: Subject {
            key: text(4)?,
            app: int(6).and_then(|n| u32::try_from(n).ok()),
            name: text(7)?,
            path: text(8),
            sha256: r.get(9).ok().flatten(),
        },
        level: *Level::ALL.get(index(10)?)?,
        reason: text(11)?,
        evidence: text(12)?.lines().map(str::to_owned).collect(),
        suggest: *Suggest::ALL.get(index(13)?)?,
        state: *FlagState::ALL.get(index(14)?)?,
        decided: int(15),
        verb: index(16)
            .and_then(|n| Suggest::ALL.get(n).copied())
            .filter(|v| *v != Suggest::Nothing),
    })
}

pub fn count_waiting(db: &Connection) -> rusqlite::Result<u32> {
    db.query_row(
        "SELECT count(*) FROM flag WHERE state=?1",
        [FlagState::Waiting as u8],
        |r| r.get(0),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A new history file of its own, removed at the end.
    pub(crate) struct Temp(pub(crate) crate::db::Db, std::path::PathBuf);

    impl Temp {
        pub(crate) fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("tc-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Temp(crate::db::open(&dir).unwrap().0.unwrap(), dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    fn flag(about: About) -> NewFlag {
        NewFlag {
            about,
            level: Level::Suspicious,
            reason: "why".into(),
            evidence: Vec::new(),
            suggest: Suggest::End,
        }
    }

    fn subject(key: &str, hash: Option<u8>) -> Subject {
        Subject {
            key: key.into(),
            app: None,
            name: key.into(),
            path: None,
            sha256: hash.map(|h| [h; 32]),
        }
    }

    fn make(
        db: &Connection,
        client: i64,
        key: &str,
        hash: Option<u8>,
        now: i64,
    ) -> Result<i64, No> {
        add(db, client, &flag(About::Event(9)), &subject(key, hash), now).unwrap()
    }

    fn set(db: &Connection, id: i64, state: FlagState) {
        db.execute("UPDATE flag SET state=?2 WHERE id=?1", [id, state as i64])
            .unwrap();
    }

    #[test]
    fn a_kept_file_is_not_flagged_again_until_it_changes() {
        let mut t = Temp::new("flags-kept");
        let db = t.0.conn();
        let id = make(db, 1, "a", Some(1), 0).unwrap();
        assert_eq!(make(db, 2, "a", Some(1), 1), Err(No::Waiting));
        set(db, id, FlagState::Later);
        assert_eq!(make(db, 2, "a", Some(1), 1), Err(No::Waiting));
        set(db, id, FlagState::Kept);
        assert_eq!(make(db, 2, "a", Some(1), 1), Err(No::Kept));
        // It cannot be read now, so it can be another one.
        assert!(make(db, 2, "a", None, 1).is_ok());
        assert!(make(db, 2, "a", Some(2), 1).is_ok());
        assert!(make(db, 2, "b", Some(1), 1).is_ok());
    }

    #[test]
    fn a_file_that_was_never_read_is_flagged_again() {
        let mut t = Temp::new("flags-unread");
        let db = t.0.conn();
        let add = |s: &Subject| add(db, 1, &flag(About::App(9)), s, 0).unwrap();
        let mut unread = subject("a", None);
        unread.path = Some(r"C:\a.exe".into());
        let id = add(&unread).unwrap();
        assert_eq!(add(&unread), Err(No::Waiting));
        for state in [FlagState::Later, FlagState::Kept] {
            set(db, id, state);
            let again = add(&unread).unwrap();
            db.execute("DELETE FROM flag WHERE id=?1", [again]).unwrap();
        }
        // Without a file, all that was judged is in the key.
        let id = add(&subject("b", None)).unwrap();
        set(db, id, FlagState::Kept);
        assert_eq!(add(&subject("b", None)), Err(No::Kept));
    }

    #[test]
    fn five_an_hour_and_twenty_waiting() {
        let mut t = Temp::new("flags-limits");
        let db = t.0.conn();
        for i in 0..5 {
            make(db, 1, &format!("a{i}"), None, 100).unwrap();
        }
        assert_eq!(make(db, 1, "more", None, 3699), Err(No::Limit));
        assert!(make(db, 1, "more", None, 3700).is_ok());
        for i in 0..14 {
            make(db, 10 + i, &format!("b{i}"), None, 100).unwrap();
        }
        assert_eq!(count_waiting(db).unwrap(), 20);
        assert_eq!(make(db, 99, "full", None, 100), Err(No::Limit));
    }

    #[test]
    fn texts_are_cleaned_and_cut() {
        let mut t = Temp::new("flags-clean");
        let db = t.0.conn();
        let mut new = flag(About::Startup("0123456789ab".into()));
        new.reason = format!("a\u{202E}b\u{200F}\n\r\tc\0{}", "é😀".repeat(600));
        new.evidence = vec!["x\ny".into(), "\u{2066}".into()];
        new.evidence.extend((0..9).map(|_| "😀".repeat(300)));
        add(db, 1, &new, &subject("s\u{202E}\nt", Some(3)), 7)
            .unwrap()
            .unwrap();
        let f = list(db).unwrap().remove(0);
        assert!(f.reason.starts_with("ab cé😀"), "{}", f.reason);
        assert_eq!(f.reason.chars().count(), 600);
        assert_eq!(f.subject.name, "s t");
        assert_eq!(f.evidence.len(), 5);
        assert_eq!(f.evidence[0], "x y");
        assert_eq!(f.evidence[1].chars().count(), 200);
        assert_eq!((f.about, f.made, f.verb), (new.about, 7, None));
        assert_eq!(f.subject.sha256, Some([3; 32]));
    }

    #[test]
    fn a_broken_row_is_left_out() {
        let mut t = Temp::new("flags-broken");
        let db = t.0.conn();
        make(db, 1, "good", None, 0).unwrap();
        db.execute_batch(
            "INSERT INTO flag(client,made,kind,key,about,subject,level,reason,evidence,suggest,state,sha256,path,verb)
             VALUES(1,0,0,'k','no number','s',0,'r','',0,0,NULL,NULL,NULL),
                   (1,0,9,'k','1','s',0,'r','',0,0,NULL,NULL,NULL),
                   (1,0,1,'k','x',x'ff',0,'r','',0,0,NULL,NULL,NULL),
                   (1,0,1,'k','x','s',-1,'r','',0,0,NULL,NULL,NULL),
                   ('t',0,1,'k','x','s',0,'r','',0,99,NULL,NULL,NULL),
                   (1,0,1,'odd','x','s',0,'r','',0,1,x'01',x'ff',77);",
        )
        .unwrap();
        let all = list(db).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(
            (all[1].subject.sha256, &all[1].subject.path, all[1].verb),
            (None, &None, None)
        );
    }
}
