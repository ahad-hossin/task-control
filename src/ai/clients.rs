//! The added AI clients and the log of what they asked. T1.
//!
//! Allowing and removing one is in `decide`.

use rusqlite::{params, Connection, Row};
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};

use crate::ai::pipe::Caller;
use crate::ai::wire::Status;
use crate::ai::{Client, ClientState};
use crate::apps::clean;

/// Days and rows the log is kept.
const LOG_SECS: i64 = 30 * 86_400;
const LOG_ROWS: i64 = 5000;
/// Longest "about" text of the log, in characters.
const ABOUT: usize = 100;

const COLUMNS: &str = "id,name,state,path,signer,sha256,made,last,key";

/// One request in the log.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub t: i64,
    pub client: i64,
    /// `Ask::tag`.
    pub ask: u8,
    pub about: String,
    pub bytes: u32,
    pub status: Status,
}

/// What is stored of a key.
pub fn key_hash(key: &[u8; 16]) -> [u8; 32] {
    let mut out = [0; 32];
    // It cannot fail with these arguments; all zeros would match no stored key.
    // SAFETY: the pseudo handle needs no open or close; both buffers are passed with their length.
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, key, &mut out) };
    out
}

/// A broken state reads as refused.
fn read(r: &Row) -> Option<Client> {
    let text = |i: usize| r.get::<_, Option<String>>(i).ok().flatten();
    let int = |i: usize| r.get::<_, Option<i64>>(i).ok().flatten();
    Some(Client {
        id: int(0)?,
        name: text(1).unwrap_or_default(),
        state: int(2)
            .and_then(|n| ClientState::ALL.get(usize::try_from(n).ok()?).copied())
            .unwrap_or(ClientState::Refused),
        path: text(3),
        signer: text(4),
        sha256: r.get(5).ok().flatten(),
        made: int(6).unwrap_or(0),
        last: int(7),
    })
}

/// The added clients, the oldest first.
pub fn list(db: &Connection) -> rusqlite::Result<Vec<Client>> {
    let mut stmt = db.prepare(&format!("SELECT {COLUMNS} FROM ai_client ORDER BY id"))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.extend(read(row));
    }
    Ok(out)
}

/// The client with the key that has this SHA-256.
pub fn by_key(db: &Connection, hash: &[u8; 32]) -> rusqlite::Result<Option<Client>> {
    let mut stmt = db.prepare(&format!("SELECT {COLUMNS} FROM ai_client"))?;
    let mut rows = stmt.query([])?;
    let mut found = None;
    while let Some(row) = rows.next()? {
        let Ok(key) = row.get::<_, [u8; 32]>(8) else {
            continue;
        };
        // Every byte of every key, so the time says nothing about how close a guess was.
        let diff = key.iter().zip(hash).fold(0, |d, (a, b)| d | (a ^ b));
        if std::hint::black_box(diff) == 0 {
            found = read(row);
        }
    }
    Ok(found)
}

/// The same program: the same valid signer and file name, which an update keeps, or without a
/// signature the same path and content.
fn same(was: &Client, is: &Caller) -> bool {
    let file = |p: &str| p.rsplit('\\').next().unwrap_or(p).to_lowercase();
    let Some(path) = was.path.as_deref() else {
        return false;
    };
    match (&was.signer, &is.signer) {
        (Some(a), Some(b)) => a == b && file(path) == file(&is.path),
        (None, None) => {
            path.to_lowercase() == is.path.to_lowercase()
                && was.sha256.is_some()
                && was.sha256 == is.sha256
        }
        _ => false,
    }
}

/// A program came with the client's key. Moves `New` or `Allowed` to `Asked` if need be, never to
/// `Allowed`.
pub fn came(
    db: &Connection,
    client: i64,
    caller: &Caller,
    now: i64,
) -> rusqlite::Result<ClientState> {
    let was = list(db)?.into_iter().find(|c| c.id == client);
    let Some(was) = was else {
        return Ok(ClientState::Refused);
    };
    db.execute("UPDATE ai_client SET last=?2 WHERE id=?1", [client, now])?;
    let state = match was.state {
        ClientState::New => ClientState::Asked,
        ClientState::Allowed if !same(&was, caller) => ClientState::Asked,
        // The stored program stays while the user is asked about it, so that what they allow is
        // what they read.
        ClientState::Asked | ClientState::Refused => return Ok(was.state),
        ClientState::Allowed => ClientState::Allowed,
    };
    db.execute(
        "UPDATE ai_client SET state=?2, path=?3, signer=?4, sha256=?5 WHERE id=?1",
        params![
            client,
            state as u8,
            caller.path,
            caller.signer,
            caller.sha256
        ],
    )?;
    Ok(state)
}

/// `ask` is `Ask::tag`.
pub fn log(
    db: &Connection,
    client: i64,
    ask: u8,
    about: &str,
    bytes: u32,
    status: Status,
    now: i64,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO ai_log(t,client,ask,about,bytes,status) VALUES(?1,?2,?3,?4,?5,?6)",
        params![now, client, ask, clean(about, ABOUT), bytes, status as u8],
    )?;
    prune(db, now)
}

pub fn prune(db: &Connection, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM ai_log WHERE t<?1",
        [now.saturating_sub(LOG_SECS)],
    )?;
    db.execute(
        "DELETE FROM ai_log WHERE id<=(SELECT id FROM ai_log ORDER BY id DESC LIMIT 1 OFFSET ?1)",
        [LOG_ROWS],
    )?;
    Ok(())
}

/// The last `limit` requests, the newest first.
pub fn recent(db: &Connection, limit: u32) -> rusqlite::Result<Vec<Entry>> {
    let mut stmt =
        db.prepare("SELECT t,client,ask,about,bytes,status FROM ai_log ORDER BY id DESC LIMIT ?1")?;
    let mut rows = stmt.query([limit])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let entry = || {
            Some(Entry {
                t: r.get(0).ok()?,
                client: r.get(1).ok()?,
                ask: r.get(2).ok()?,
                about: r.get(3).ok()?,
                bytes: r.get(4).ok()?,
                status: *Status::ALL.get(r.get::<_, u8>(5).ok()? as usize)?,
            })
        };
        out.extend(entry());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::flags::tests::Temp;

    fn added(db: &Connection, key: u8) -> i64 {
        db.execute(
            "INSERT INTO ai_client(name,key,state,made) VALUES('AI',?1,0,1)",
            [key_hash(&[key; 16])],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn caller(path: &str, signer: Option<&str>, hash: u8) -> Caller {
        Caller {
            path: path.into(),
            signer: signer.map(str::to_owned),
            sha256: Some([hash; 32]),
        }
    }

    fn allow(db: &Connection) {
        db.execute_batch("UPDATE ai_client SET state=2").unwrap();
    }

    #[test]
    fn only_the_right_key_finds_a_client() {
        let mut t = Temp::new("clients-key");
        let db = t.0.conn();
        let id = added(db, 1);
        db.execute_batch("INSERT INTO ai_client(name,key,state,made) VALUES(x'ff','short',9,'t')")
            .unwrap();
        assert_eq!(by_key(db, &key_hash(&[1; 16])).unwrap().unwrap().id, id);
        assert_eq!(by_key(db, &key_hash(&[2; 16])).unwrap(), None);
        assert_eq!(list(db).unwrap()[1].state, ClientState::Refused);
    }

    #[test]
    fn coming_never_allows() {
        use ClientState::{Allowed, Asked, Refused};
        let mut t = Temp::new("clients-came");
        let db = t.0.conn();
        let id = added(db, 1);
        let signed = caller(r"C:\a\ai.exe", Some("Maker"), 1);
        let other = caller(r"C:\b\evil.exe", None, 2);
        assert_eq!(came(db, id, &signed, 5).unwrap(), Asked);
        // Another program does not take the place of the one the user reads about.
        assert_eq!(came(db, id, &other, 6).unwrap(), Asked);
        let stored = list(db).unwrap().remove(0);
        assert_eq!(
            (stored.path, stored.last),
            (Some(signed.path.clone()), Some(6))
        );
        allow(db);
        // An update keeps signer and file name.
        let updated = caller(r"C:\a\2\AI.exe", Some("Maker"), 3);
        assert_eq!(came(db, id, &updated, 7).unwrap(), Allowed);
        assert_eq!(came(db, id, &other, 8).unwrap(), Asked);
        allow(db);
        assert_eq!(came(db, id, &other, 9).unwrap(), Allowed);
        let changed = caller(r"C:\b\evil.exe", None, 4);
        assert_eq!(came(db, id, &changed, 10).unwrap(), Asked);
        db.execute_batch("UPDATE ai_client SET state=3").unwrap();
        assert_eq!(came(db, id, &signed, 11).unwrap(), Refused);
        assert_eq!(came(db, 99, &signed, 12).unwrap(), Refused);
    }

    #[test]
    fn the_log_is_cut_by_age_and_rows() {
        let mut t = Temp::new("clients-log");
        let db = t.0.conn();
        log(db, 1, 0, "old\n\u{202E}", 3, Status::Ok, 0).unwrap();
        assert_eq!(recent(db, 9).unwrap()[0].about, "old");
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
             INSERT INTO ai_log(t,client,ask,about,bytes,status) SELECT 100,1,0,'',0,0 FROM n",
        )
        .unwrap();
        log(db, 1, 8, "new", 3, Status::Busy, 100).unwrap();
        let count = |db: &Connection| -> i64 {
            db.query_row("SELECT count(*) FROM ai_log", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count(db), 5000);
        assert_eq!(recent(db, 1).unwrap()[0].status, Status::Busy);
        prune(db, 101 + LOG_SECS).unwrap();
        assert_eq!(count(db), 0);
    }
}
