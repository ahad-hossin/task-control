//! New and updated apps. E6. All texts here are stored, so they are English.

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension};

use super::{store, Event, Kind, Who, WINDOWS_FILES};
use crate::apps::{clean, windows_dir, AppMeta};
use crate::facts::{same_maker, Facts, Sign};
use crate::recorder::Shared;

/// Within this long, the 4th new app of one maker or folder and those after it are one event.
const FLOOD: i64 = 600;

/// What the row of an app holds before the new facts are stored.
struct Stored {
    path: String,
    sign: Option<i64>,
    sha256: Option<Vec<u8>>,
    size: Option<i64>,
    version: String,
    first_seen: i64,
}

/// Called by the writer thread each time the file of an app has been read, before `new` takes
/// the place of what is stored: the row of the app in `conn` still has the facts before it.
pub fn on_facts(shared: &Arc<Shared>, conn: &Connection, app: u32, new: &Facts) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs() as i64);
    let Ok(Some(ev)) = detect(conn, app, new, now) else {
        return;
    };
    if store::put(conn, &[ev]).is_ok() {
        let _ = store::refresh(shared, conn);
    }
}

fn detect(conn: &Connection, app: u32, new: &Facts, now: i64) -> rusqlite::Result<Option<Event>> {
    // The file could not be read.
    if (new.size, new.mtime) == (0, 0) {
        return Ok(None);
    }
    let old = conn
        .prepare_cached(
            "SELECT path,sign,sha256,file_size,version,first_seen FROM app WHERE id=?1",
        )?
        .query_row([app], |r| {
            Ok(Stored {
                path: r.get(0)?,
                sign: r.get(1)?,
                sha256: r.get(2)?,
                size: r.get(3)?,
                version: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                first_seen: r.get(5)?,
            })
        })
        .optional()?;
    let Some(old) = old else {
        return Ok(None);
    };
    if old.sign.is_some() || old.sha256.is_some() {
        let changed = match (&old.sha256, &new.sha256) {
            (Some(was), Some(is)) => was[..] != is[..],
            _ => old.size != i64::try_from(new.size).ok() || old.version != new.version,
        };
        let lines = [("Old version", &old.version), ("New version", &new.version)]; // lang: no
        let detail = lines.iter().filter(|(_, v)| !v.is_empty());
        let detail: Vec<_> = detail.map(|(l, v)| format!("{l}: {v}")).collect();
        let ev = || {
            event(
                Kind::AppUpdated,
                app,
                &old.path,
                new,
                detail.join("\n"),
                now,
            )
        };
        return Ok(changed.then(ev));
    }
    // Never read before. What ran before detection began is known.
    let from: Option<i64> = conn
        .query_row("SELECT value FROM meta WHERE key='events_from'", [], |r| {
            r.get(0)
        })
        .optional()?;
    if from.is_none_or(|from| old.first_seen < from) || new.sha256.is_none() {
        return Ok(None);
    }

    if let Some(before) = moved_from(conn, app, &old.path, new)? {
        let detail = format!("From: {}\nTo: {}", folder(&before), folder(&old.path)); // lang: no
        let ev = event(Kind::AppUpdated, app, &old.path, new, detail, now);
        return Ok(Some(ev));
    }
    let detail = format!("File: {}", old.path); // lang: no
    let mut ev = event(Kind::NewApp, app, &old.path, new, detail, now);
    if ev.key != WINDOWS_FILES {
        if let Some(group) = flood(conn, app, &old.path, new, now)? {
            ev.subject = clean(&group, 128);
            ev.key = group;
            ev.who = Who::Nobody;
        }
    }
    Ok(Some(ev))
}

fn folder(path: &str) -> &str {
    path.rsplit_once('\\').map_or(path, |p| p.0)
}

fn file_name(path: &str) -> String {
    path.rsplit('\\').next().unwrap_or(path).to_lowercase()
}

fn event(kind: Kind, app: u32, path: &str, new: &Facts, detail: String, now: i64) -> Event {
    let windows = format!("{}\\", windows_dir()).to_lowercase();
    let ours = new.sign == Sign::Valid
        && new.signer.starts_with("Microsoft ") // lang: no
        && path.to_lowercase().starts_with(&windows);
    let (key, subject, who) = match ours {
        true => (WINDOWS_FILES.into(), "Files of Windows".into(), Who::Nobody), // lang: no
        false => {
            let name = match new.name.is_empty() {
                true => Path::new(path)
                    .file_name()
                    .map_or(path.into(), |n| n.to_string_lossy()),
                false => new.name.as_str().into(),
            };
            (app.to_string(), clean(&name, 128), Who::App(app))
        }
    };
    Event {
        t: now,
        until: now,
        kind,
        who,
        key,
        subject,
        detail,
        n: 1,
    }
}

fn maker(path: &str, sign: Sign, signer: &str, package: &str) -> AppMeta {
    AppMeta {
        path: path.into(),
        sign,
        signer: signer.into(),
        package: package.into(),
        ..AppMeta::default()
    }
}

/// The path of a known app with the same file name and maker at another place.
fn moved_from(
    conn: &Connection,
    app: u32,
    path: &str,
    new: &Facts,
) -> rusqlite::Result<Option<String>> {
    let mine = maker(path, new.sign, &new.signer, &new.package);
    let name = file_name(path);
    let mut stmt = conn
        .prepare_cached("SELECT path,sign,signer,package FROM app WHERE id<>?1 ORDER BY id DESC")?;
    let mut rows = stmt.query([app])?;
    while let Some(r) = rows.next()? {
        let other: String = r.get(0)?;
        if file_name(&other) != name {
            continue;
        }
        let signer: Option<String> = r.get(2)?;
        let package: Option<String> = r.get(3)?;
        let theirs = maker(
            &other,
            Sign::from_stored(r.get(1)?),
            &signer.unwrap_or_default(),
            &package.unwrap_or_default(),
        );
        if same_maker(&mine, &theirs) {
            return Ok(Some(other));
        }
    }
    Ok(None)
}

/// The signer, or without a signature the folder, once 3 others of it were new just before.
fn flood(
    conn: &Connection,
    app: u32,
    path: &str,
    new: &Facts,
    now: i64,
) -> rusqlite::Result<Option<String>> {
    let signed = new.sign == Sign::Valid && !new.signer.is_empty();
    let group = if signed { &new.signer } else { folder(path) };
    let mut stmt = conn.prepare_cached(
        "SELECT path,sign,signer FROM app WHERE id<>?1 AND first_seen>=?2 AND sha256 IS NOT NULL",
    )?;
    let mut rows = stmt.query((app, now - FLOOD))?;
    let mut others = 0;
    while let Some(r) = rows.next()? {
        let other: String = r.get(0)?;
        let valid = Sign::from_stored(r.get(1)?) == Sign::Valid;
        let signer: Option<String> = r.get(2)?;
        let same = match signed {
            true => valid && signer.as_deref() == Some(group),
            false => !valid && folder(&other).eq_ignore_ascii_case(group),
        };
        others += u32::from(same);
    }
    Ok((others >= 3).then(|| group.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::store::{page, Filter};
    use crate::events::{on_db, test_writer};
    use crate::recorder::WriterMsg;

    fn facts(sign: Sign, signer: &str, hash: u8, version: &str) -> Facts {
        Facts {
            size: 10,
            mtime: i64::from(hash),
            sign,
            signer: signer.into(),
            sha256: Some([hash; 32]),
            version: version.into(),
            ..Facts::default()
        }
    }

    #[test]
    fn what_is_new_and_what_is_updated() {
        let (shared, dir, thread) = test_writer("app-events");
        let to = shared.clone();
        on_db(&shared, move |c| {
            c.execute("INSERT OR REPLACE INTO meta VALUES('events_from',100)", [])
                .unwrap();
            let add = |id: u32, path: &str, first: i64| {
                c.execute(
                    "INSERT INTO app(id,path,first_seen) VALUES(?1,?2,?3)",
                    (id, path, first),
                )
                .unwrap();
            };
            let read = |id: u32, f: Facts| {
                on_facts(&to, c, id, &f);
                c.execute(
                    "UPDATE app SET sign=?2,signer=?3,sha256=?4,file_size=?5,version=?6 WHERE id=?1",
                    (id, f.sign.stored(), &f.signer, f.sha256, 10, &f.version),
                )
                .unwrap();
            };
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let now = now.as_secs() as i64;
            // Known before detection began, then changed.
            add(1, r"C:\old\a.exe", 50);
            read(1, facts(Sign::None, "", 1, "1"));
            read(1, facts(Sign::None, "", 1, "1"));
            read(1, facts(Sign::None, "", 2, "2"));
            // A file that could not be read.
            add(2, r"C:\x\gone.exe", now);
            read(2, Facts::default());
            // New, then moved to the folder of the next version.
            add(3, r"C:\app\1.0\b.exe", now);
            read(3, facts(Sign::Valid, "Maker", 3, "1"));
            add(4, r"C:\app\2.0\b.exe", now);
            read(4, facts(Sign::Valid, "Maker", 4, "2"));
            // Four of one maker: the 4th is under its name. 3 and 4 above count.
            add(5, r"C:\m\c.exe", now);
            read(5, facts(Sign::Valid, "Maker", 5, "1"));
            add(6, r"C:\m\d.exe", now);
            read(6, facts(Sign::Valid, "Maker", 6, "1"));
            let all = page(c, &Filter::default(), None, 20).unwrap();
            let got: Vec<_> = all
                .iter()
                .rev()
                .map(|s| (s.ev.kind, s.ev.key.clone()))
                .collect();
            let (new, up) = (Kind::NewApp, Kind::AppUpdated);
            let want = [(up, "1"), (new, "3"), (up, "4"), (new, "5"), (new, "Maker")];
            assert_eq!(got, want.map(|(k, key)| (k, key.to_owned())));
        })
        .unwrap();
        shared.writer.get().unwrap().send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
