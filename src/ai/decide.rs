//! What the user decides. Nothing that serves the AI may use this. T1.
//!
//! Every change is made on the writer thread; `Shared::flags_gen` goes up once it is stored.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

use crate::ai::{clients, flags, ClientState, FlagState, Suggest};
use crate::apps::clean;
use crate::recorder::{Reply, Shared};
use crate::ui::actions::Verb;

/// Longest name of a client, in characters.
const NAME: usize = 100;

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Runs `job`, then brings the count of waiting flags up to date.
fn write(
    shared: &Arc<Shared>,
    job: impl FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static,
) {
    let counts = shared.clone();
    shared.write_db(Box::new(move |db| {
        job(db.conn())?;
        let n = flags::count_waiting(db.conn())?;
        counts.flags_waiting.store(n, Relaxed);
        counts.flags_gen.fetch_add(1, Relaxed);
        Ok(Reply::Done)
    }));
}

/// Reads the count of waiting flags from the file, for the start of the program.
pub fn refresh(shared: &Arc<Shared>) {
    write(shared, |_| Ok(()));
}

pub fn flag(shared: &Arc<Shared>, id: i64, state: FlagState, verb: Option<Verb>) {
    let verb = verb.and_then(|v| match v {
        Verb::Kill | Verb::KillOne(_) | Verb::KillTree(_) => Some(Suggest::End),
        Verb::Disable => Some(Suggest::Disable),
        Verb::Block => Some(Suggest::Block),
        _ => None,
    });
    // Waiting again is not decided.
    let decided = (state != FlagState::Waiting).then(unix_now);
    write(shared, move |db| {
        db.execute(
            "UPDATE flag SET state=?2, decided=?3, verb=?4 WHERE id=?1",
            params![id, state as u8, decided, verb.map(|v| v as u8)],
        )?;
        Ok(())
    });
}

/// Only a client whose program we have seen, and so the user could read.
pub fn allow(shared: &Arc<Shared>, client: i64) {
    write(shared, move |db| {
        db.execute(
            "UPDATE ai_client SET state=?2 WHERE id=?1 AND path IS NOT NULL",
            params![client, ClientState::Allowed as u8],
        )?;
        Ok(())
    });
}

pub fn refuse(shared: &Arc<Shared>, client: i64) {
    write(shared, move |db| {
        db.execute(
            "UPDATE ai_client SET state=?2 WHERE id=?1",
            params![client, ClientState::Refused as u8],
        )?;
        Ok(())
    });
}

/// Its flags and its log stay.
pub fn remove(shared: &Arc<Shared>, client: i64) {
    write(shared, move |db| {
        db.execute("DELETE FROM ai_client WHERE id=?1", [client])?;
        Ok(())
    });
}

/// Adds a client and returns its key, which is not stored: only its SHA-256 is.
pub fn add_client(shared: &Arc<Shared>, name: &str) -> Option<[u8; 16]> {
    let mut key = [0; 16];
    // SAFETY: no algorithm handle with this flag; the buffer is passed with its length.
    unsafe { BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .ok()?;
    let name = clean(name, NAME);
    let hash = clients::key_hash(&key);
    let (tx, rx) = sync_channel(1);
    write(shared, move |db| {
        db.execute(
            "INSERT INTO ai_client(name,key,state,made) VALUES(?1,?2,?3,?4)",
            params![name, hash, ClientState::New as u8, unix_now()],
        )?;
        let _ = tx.send(());
        Ok(())
    });
    // A key that was not stored would be no use to anyone.
    rx.recv_timeout(Duration::from_secs(3)).ok()?;
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::pipe::Caller;
    use crate::ai::{About, Level, NewFlag, Subject};
    use crate::recorder::{spawn_writer, WriterMsg};

    fn read<T: Send + 'static>(
        shared: &Arc<Shared>,
        job: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> T {
        let (tx, rx) = sync_channel(1);
        shared.write_db(Box::new(move |db| {
            let _ = tx.send(job(db.conn())?);
            Ok(Reply::Done)
        }));
        rx.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    #[test]
    fn what_the_user_decides_is_stored() {
        let dir = std::env::temp_dir().join(format!("tc-decide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Shared::new(Some(dir.clone()));
        let writer = spawn_writer(shared.clone()).1;

        let key = add_client(&shared, "Claude\n\u{202E}Desktop").unwrap();
        assert_ne!(key, add_client(&shared, "Other").unwrap());
        let hash = clients::key_hash(&key);
        let client = read(&shared, move |db| clients::by_key(db, &hash)).unwrap();
        assert_eq!(
            (client.name.as_str(), client.state),
            ("Claude Desktop", ClientState::New)
        );
        let id = client.id;
        let state = |shared| {
            read(shared, move |db| clients::by_key(db, &hash))
                .unwrap()
                .state
        };
        allow(&shared, id);
        assert_eq!(state(&shared), ClientState::New);
        let caller = Caller {
            path: r"C:\ai.exe".into(),
            signer: None,
            sha256: Some([1; 32]),
        };
        read(&shared, move |db| clients::came(db, id, &caller, 1));
        allow(&shared, id);
        assert_eq!(state(&shared), ClientState::Allowed);
        refuse(&shared, id);
        assert_eq!(state(&shared), ClientState::Refused);

        let new = NewFlag {
            about: About::App(1),
            level: Level::Look,
            reason: String::new(),
            evidence: Vec::new(),
            suggest: Suggest::Nothing,
        };
        let subject = Subject {
            key: "k".into(),
            app: Some(1),
            name: "n".into(),
            path: None,
            sha256: None,
        };
        let made = read(&shared, move |db| flags::add(db, id, &new, &subject, 1)).unwrap();
        refresh(&shared);
        read(&shared, |_| Ok(()));
        assert_eq!(shared.flags_waiting.load(Relaxed), 1);
        flag(&shared, made, FlagState::Acted, Some(Verb::Kill));
        let f = read(&shared, flags::list).remove(0);
        assert_eq!((f.state, f.verb), (FlagState::Acted, Some(Suggest::End)));
        assert!(f.decided.is_some());
        assert_eq!(shared.flags_waiting.load(Relaxed), 0);
        flag(&shared, made, FlagState::Waiting, None);
        let f = read(&shared, flags::list).remove(0);
        assert_eq!((f.decided, f.verb), (None, None));

        remove(&shared, id);
        assert_eq!(read(&shared, clients::list).len(), 1);
        // The ID of a removed client is not given to the next, which would see its flags.
        let last = read(&shared, clients::list)[0].id;
        remove(&shared, last);
        add_client(&shared, "New").unwrap();
        assert!(read(&shared, clients::list)[0].id > last);

        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        let _ = writer.join();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_key_without_a_history_file() {
        assert_eq!(add_client(&Shared::new(None), "AI"), None);
    }
}
