//! Alerts that come from what is known already: events, new startup items, services and drivers, the
//! free space of the drives, and a play that has ended.

use std::net::IpAddr;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, Result};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

use super::rules::{file_facts, odd_place, place_name, spared, unsigned};
use super::store::{put, put_one, Found};
use super::{refresh, text, unix_now, Cause, DAY};
use crate::ai::Level;
use crate::apps::{clean, windows_dir, AppMeta};
use crate::db::Db;
use crate::events::{Event, Kind};
use crate::facts::{self, Facts};
use crate::hitch::Summary;
use crate::lang;
use crate::recorder::{lock, Reply, Shared};
use crate::system::{disks, startup};
use crate::ui::fmt;

/// Crashes in a day of a program that nobody sees, until it is told.
const OFTEN: u32 = 3;
/// A file is new on this PC for so long.
const YOUNG: i64 = 7 * DAY;
/// Startup items looked at after one scan.
const MOST: usize = 10;
const GB: u64 = 1 << 30;

fn detail<'a>(ev: &'a Event, label: &str) -> Option<&'a str> {
    let mut lines = ev.detail.lines().filter_map(|l| l.split_once(": "));
    lines.find(|l| l.0 == label).map(|l| l.1)
}

/// Called on the writer thread once these events are stored. Nothing here can undo that.
pub(crate) fn on_events(shared: &Arc<Shared>, db: &Connection, evs: &[Event]) {
    let now = unix_now();
    let (mut all, mut new) = (Vec::new(), Vec::new());
    // What was read late from a log is history.
    for ev in evs.iter().filter(|e| e.n > 0 && (now - e.t).abs() < DAY) {
        match ev.kind {
            Kind::Crash => all.extend(crash(shared, db, ev).ok().flatten()),
            Kind::Hang => {
                let _ = hang(db, ev);
            }
            Kind::Unexpected => all.extend(restart(db, ev)),
            Kind::DiskHealth => all.extend(health(db, ev)),
            Kind::Hosts => all.extend(hosts(db, ev)),
            Kind::StartupAdded | Kind::StartupChanged | Kind::ServiceAdded | Kind::DriverAdded => {
                new.push((ev.clone(), stored(db, ev).map(|s| s.0)));
            }
            _ => {}
        }
    }
    let _ = put(shared, db, &all, now);
    if new.is_empty() {
        return;
    }
    // Reading a file takes time, which this thread does not have.
    let shared = shared.clone();
    let look = move || {
        // SAFETY: plain call on the current thread. Failing leaves the priority as it is.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        for (ev, id) in new.iter().take(MOST) {
            added(&shared, ev, *id);
        }
    };
    let _ = std::thread::Builder::new().name("look".into()).spawn(look);
}

/// ID, app and count of the stored event this one is in.
fn stored(db: &Connection, ev: &Event) -> Option<(i64, Option<u32>, u32)> {
    let sql =
        "SELECT id,app,n FROM event WHERE kind=?1 AND key=?2 ORDER BY t DESC, id DESC LIMIT 1";
    let mut stmt = db.prepare_cached(sql).ok()?;
    let row = stmt.query_row((ev.kind as u8, &ev.key), |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    });
    row.ok()
}

fn crash(shared: &Shared, db: &Connection, ev: &Event) -> Result<Option<Found>> {
    let (id, app, n) = stored(db, ev).unwrap_or((0, None, ev.n));
    let path = detail(ev, "File").unwrap_or(&ev.subject); // lang: no
    let known = app.and_then(|app| lock(&shared.apps).meta(app).cloned());
    let meta = known.unwrap_or_else(|| AppMeta {
        path: path.into(),
        name: ev.subject.clone(),
        ..AppMeta::default()
    });
    let seen = app.is_some_and(|app| lock(&shared.alerts.front).contains_key(&app));
    if spared(&meta) || !(seen || n >= OFTEN) {
        return Ok(None);
    }
    let mut f = Found::new(Cause::Crash, &meta.path, &meta.name, ev.t);
    (f.app, f.event) = (app, Some(id).filter(|id| *id > 0));
    f.path = meta.path.contains('\\').then(|| meta.path.clone());
    // Those before it were not told.
    let first: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM alert WHERE cause=?1 AND key=?2 AND state<2)",
        (Cause::Crash as i64, &f.key),
        |r| r.get(0),
    )?;
    f.n = if first && !seen { n } else { ev.n };
    if n >= OFTEN {
        f.level = Level::Suspicious;
    }
    if !seen {
        f.fact("Runs", text::HIDDEN); // lang: no
    }
    let labels = ["Failed in", "Error code"]; // lang: no
    for label in labels {
        if let Some(v) = detail(ev, label) {
            f.fact(label, v);
        }
    }
    file_facts(&mut f, &meta);
    // It hung, and then crashed: that is one thing.
    db.execute(
        "DELETE FROM alert WHERE cause=?1 AND key=?2 AND state=0 AND abs(last-?3)<600",
        (Cause::NotResponding as i64, &f.key, ev.t),
    )?;
    Ok(Some(f))
}

/// Windows has noted a hang that was seen while it lasted. One that was not is not told: whoever
/// closed that window was asked by Windows already.
fn hang(db: &Connection, ev: &Event) -> Result<()> {
    if let Some((id, ..)) = stored(db, ev) {
        db.execute(
            "UPDATE alert SET event=?1 WHERE cause=?2 AND key=?3 AND abs(last-?4)<600",
            (id, Cause::NotResponding as i64, &ev.key, ev.t),
        )?;
    }
    Ok(())
}

// lang: no
fn restart(db: &Connection, ev: &Event) -> Option<Found> {
    // Whoever held the button down knows.
    if detail(ev, "Power button").is_some() {
        return None;
    }
    let mut f = Found::new(Cause::Restarted, "windows", "Windows", ev.t);
    f.event = stored(db, ev).map(|s| s.0);
    for label in ["Error code of Windows", "Meanwhile"] {
        if let Some(v) = detail(ev, label) {
            f.fact(label, v);
        }
    }
    Some(f)
}

fn health(db: &Connection, ev: &Event) -> Option<Found> {
    let mut f = Found::new(Cause::DiskHealth, &ev.key, &ev.subject, ev.t);
    (f.level, f.event) = (Level::Dangerous, stored(db, ev).map(|s| s.0));
    f.fact("The disk says", detail(ev, "The drive reports")?); // lang: no
    Some(f)
}

/// Whether an address is one that a web address does not have by accident.
fn elsewhere(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_broadcast()
                // Shared by providers, and used by private networks such as Tailscale.
                || (ip.octets()[0] == 100 && ip.octets()[1] & 0xC0 == 64))
        }
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            !(ip.is_loopback()
                || ip.is_unspecified()
                || first & 0xFE00 == 0xFC00
                || first & 0xFFC0 == 0xFE80
                || ip.to_ipv4_mapped().is_some_and(|ip| !elsewhere(&ip.into())))
        }
    }
}

/// Without these nobody is warned of anything, or gets the fixes.
const PROTECT: [&str; 14] = [
    "windowsupdate.com",
    "update.microsoft.com",
    "wdcp.microsoft.com",
    "smartscreen.microsoft.com",
    "virustotal.com",
    "malwarebytes.com",
    "kaspersky.com",
    "bitdefender.com",
    "avast.com",
    "avg.com",
    "eset.com",
    "norton.com",
    "mcafee.com",
    "sophos.com",
];

/// Ad blockers, Docker and developers change this file all the time: they lead names to this PC or
/// to the own network. Told is only a name that leads to somebody else, and one of a protection.
fn hosts(db: &Connection, ev: &Event) -> Option<Found> {
    let added = ev.detail.lines().filter_map(|l| l.strip_prefix("Added: ")); // lang: no
    let (name, ip) = added
        .filter_map(|line| {
            let mut words = line.split('#').next()?.split_whitespace();
            let ip: IpAddr = words.next()?.parse().ok()?;
            let bad = |name: &&str| {
                let name = name.to_lowercase();
                let of = |d: &&str| name == **d || name.ends_with(&format!(".{d}"));
                elsewhere(&ip) || PROTECT.iter().any(of)
            };
            Some((words.find(bad)?, ip))
        })
        .next()?;
    let mut f = Found::new(Cause::Unsafe, &format!("hosts|{name}|{ip}"), name, ev.t);
    (f.level, f.event) = (Level::Dangerous, stored(db, ev).map(|s| s.0));
    f.fact(
        "Leads to", // lang: no
        if elsewhere(&ip) {
            ip.to_string()
        } else {
            "Nowhere".into() // lang: no
        },
    );
    f.fact("Changed in", "The hosts file of Windows"); // lang: no
    Some(f)
}

/// Something new starts with Windows. Blocks while its file is read.
fn added(shared: &Arc<Shared>, ev: &Event, event: Option<i64>) {
    let found = match ev.kind {
        Kind::ServiceAdded | Kind::DriverAdded => detail(ev, "File").map(str::to_owned), // lang: no
        // The command was cut where it is very long; then there is no such file.
        _ => detail(ev, "Command") // lang: no
            .and_then(startup::file_of)
            .and_then(|p| p.into_os_string().into_string().ok()),
    };
    let Some(path) = found else {
        return;
    };
    let facts = facts::read(&path);
    let now = unix_now();
    let created = facts::more(&path).created;
    let from = lock(&shared.settings)
        .get("events_from")
        .and_then(|v| v.parse().ok());
    let driver = ev.kind == Kind::DriverAdded;
    let (app, meta) = {
        let mut apps = lock(&shared.apps);
        // A driver never runs as a program, so it is no app.
        let app = (!driver).then(|| apps.intern(&path));
        (app, app.and_then(|a| apps.meta(a).cloned()))
    };
    let seen = meta.map_or(0, |m| m.first_seen);
    let Some(mut f) = unsafe_item(ev, &path, &facts, (seen, created, from), now) else {
        return;
    };
    (f.app, f.event) = (app, event);
    let to = shared.clone();
    shared.write_db(Box::new(move |db: &mut Db| {
        if let Some(app) = app {
            // It may not have run yet.
            db.insert_app(app, &path, now)?;
        }
        put(&to, db.conn(), &[f], now)?;
        Ok(Reply::Done)
    }));
}

/// `seen`: when the app first ran (0: never), when its file was made on this PC, and since when
/// Task Control notices what is new.
fn unsafe_item(
    ev: &Event,
    path: &str,
    facts: &Facts,
    (seen, created, from): (i64, Option<i64>, Option<i64>),
    now: i64,
) -> Option<Found> {
    let meta = AppMeta {
        path: path.into(),
        name: match facts.name.is_empty() {
            true => ev.subject.clone(),
            false => clean(&facts.name, crate::apps::MAX_NAME),
        },
        publisher: clean(&facts.company, crate::apps::MAX_NAME),
        sign: facts.sign,
        ..AppMeta::default()
    };
    // A program that has long been here and now starts with Windows was told to do so.
    let recent = seen == 0 || (now - seen).abs() < 2 * DAY;
    // In the first days everything is new to us, so its file has to be new too.
    let first_days = from.is_none_or(|from| now < from + 2 * DAY);
    let young = created.is_some_and(|c| (now - c).abs() < YOUNG);
    if !unsigned(&meta) || !recent || (first_days && !young) || spared(&meta) {
        return None;
    }
    let mut f = Found::new(Cause::Unsafe, path, &meta.name, now);
    (f.path, f.sha256) = (Some(path.into()), facts.sha256);
    f.level = match odd_place(path) {
        true => Level::Dangerous,
        false => Level::Suspicious,
    };
    // lang: no
    f.fact(
        "Starts",
        match ev.kind {
            Kind::ServiceAdded => "With Windows, as a service",
            Kind::DriverAdded => "With Windows, as a driver",
            _ => "When you sign in",
        },
    );

    if odd_place(path) {
        f.fact("Place", place_name(path)); // lang: no
    }
    file_facts(&mut f, &meta);
    Some(f)
}

// ----- A play that stuttered -----

/// The game was closed, or has been left for a while. Call it once for each play. Few stutters are not
/// told.
pub(crate) fn stutter(shared: &Arc<Shared>, game: u32, play: &Summary) {
    let found = {
        let apps = lock(&shared.apps);
        stuttered(game, play, |app| apps.meta(app).cloned())
    };
    let Some(found) = found else {
        return;
    };
    let to = shared.clone();
    shared.write_db(Box::new(move |db: &mut Db| {
        put(&to, db.conn(), &[found], unix_now())?;
        Ok(Reply::Done)
    }));
}

// Stored in English, like all facts.
// lang: no
pub(super) fn stuttered(
    game: u32,
    play: &Summary,
    meta: impl Fn(u32) -> Option<AppMeta>,
) -> Option<Found> {
    let worst = play.worst.filter(|_| play.tells())?;
    let meta_of_game = meta(game)?;
    let (path, name) = (meta_of_game.path, meta_of_game.name);
    let mut f = Found::new(Cause::Stutter, &path, &name, worst.from);
    // "That time on the graph" shows the worst of it.
    (f.app, f.path, f.last) = (Some(game), Some(path), worst.to);
    f.value = Some(play.count.into());
    let time = |t| lang::english(|| fmt::axis_time(t, DAY));
    let (n, secs) = (play.count, i64::from(play.secs));
    f.fact("Stutters", format!("{n} in {}", text::span(secs)));
    f.fact("Longest", format!("{} ms", play.longest_ms));
    f.fact(
        "Worst time",
        format!("{} to {}", time(worst.from), time(worst.to)),
    );
    let Some(blame) = play.blame else {
        if let Some(what) = play.lasting {
            f.fact(text::LASTING, text::busy(what, ""));
        }
        return Some(f);
    };
    let app = blame.what.app();
    let name = match app {
        Some(app) => meta(app)?.name,
        None => String::new(),
    };
    f.usual = app.map(u64::from);
    let busy = text::busy(blame.what, &name);
    f.fact(text::BESIDE, format!("{busy}, {} of {n}", blame.hits));
    // A third of the time can be enough for a name. That is not "only".
    let calm = match blame.calm {
        0 => "Never".into(),
        1..=99 => "Under 1% of the time".into(),
        v @ ..=999 => format!("Only {} of the time", text::percent(v.into())),
        v => format!("{} of the time", text::percent(v.into())),
    };
    f.fact("While it ran well", calm);
    Some(f)
}

// ----- Free space -----

/// Days until a drive is full if it goes on like in the last week. `None`: it does not fill up
/// steadily, or nobody knows. `rows`: time, free and total bytes, oldest first.
fn days_left(rows: &[(i64, u64, u64)], now: i64) -> Option<i64> {
    let (last, free, _) = *rows.last()?;
    // The free space at the end of each day.
    let mut ends: Vec<(i64, u64)> = Vec::new();
    for &(t, free, _) in rows.iter().filter(|r| r.0 > now - 7 * DAY) {
        match ends.last_mut() {
            Some(e) if e.0 / DAY == t / DAY => *e = (t, free),
            _ => ends.push((t, free)),
        }
    }
    let (start, before) = *ends.first()?;
    let steps = ends.len() - 1;
    let falls = ends.windows(2).filter(|w| w[1].1 < w[0].1).count();
    // One large download is no pace: it has to fall on most days, and lately too.
    if last - start < 5 * DAY || steps < 4 || falls * 4 < steps * 3 {
        return None;
    }
    let pace = |(t, was): (i64, u64)| {
        let lost = was.checked_sub(free)?;
        Some(lost as f64 / (last - t).max(1) as f64 * DAY as f64)
    };
    let recent = ends.iter().rev().find(|e| last - e.0 >= 3 * DAY)?;
    let pace = pace((start, before))?.min(pace(*recent)?);
    (pace >= 1.0).then(|| (free as f64 / pace).round() as i64)
}

/// Looks at the drives after their free space was stored. Key and name of each.
pub(crate) fn space(shared: &Arc<Shared>, db: &Connection, drives: &[(String, String)], now: i64) {
    let _ = drives.iter().try_for_each(|(key, name)| {
        let rows = disks::space(db, key, now - 7 * DAY, now + DAY)?;
        let live = db
            .query_row(
                "SELECT live FROM alert WHERE cause=?1 AND key=?2 ORDER BY id DESC LIMIT 1",
                (Cause::DiskFull as i64, key.to_lowercase()),
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
        let mut f = Found::new(Cause::DiskFull, key, name, now);
        let full = full(&rows, name, now, &mut f);
        // Hours of the same are one time.
        f.n = u32::from(!live);
        f.live = full;
        match (live, full) {
            (false, true) => put(shared, db, &[f], now),
            (true, _) => {
                put_one(db, &f, now)?;
                refresh(shared, db)
            }
            (false, false) => Ok(()),
        }
    });
}

fn full(rows: &[(i64, u64, u64)], name: &str, now: i64, f: &mut Found) -> bool {
    let Some(&(_, free, total)) = rows.last() else {
        return false;
    };
    f.value = Some(free / 1024);
    f.usual = Some(total / 1024);
    // Small ones, as for the recovery of Windows, are full from the start.
    let windows = windows_dir()
        .get(..2)
        .is_some_and(|d| name.get(..2).is_some_and(|n| n.eq_ignore_ascii_case(d)));
    if total < 32 * GB && !windows {
        return false;
    }
    if free < total / 20 && free < 10 * GB {
        f.level = Level::Suspicious;
        return true;
    }
    match days_left(rows, now).filter(|_| free < total / 4) {
        Some(days @ ..=7) => {
            f.fact("Full in", text::span(days.max(1) * DAY)); // lang: no
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::Sign;

    fn ev(kind: Kind, detail: &str) -> Event {
        Event {
            t: 1000,
            until: 1000,
            kind,
            who: crate::events::Who::Nobody,
            key: "k".into(),
            subject: "Thing".into(),
            detail: detail.into(),
            n: 1,
        }
    }

    #[test]
    fn hosts_lines() {
        let db = Connection::open_in_memory().unwrap();
        let told = |lines: &str| hosts(&db, &ev(Kind::Hosts, lines)).map(|f| (f.name, f.key));
        for fine in [
            "Added: 0.0.0.0 ads.example.com",
            "Added: 127.0.0.1 my-app.local # mine",
            "Added: 192.168.1.20 host.docker.internal\nAdded: 192.168.1.20 gateway.docker.internal",
            "Added: 100.100.4.4 nas",
            "Added: ::1 localhost",
            "Added: # To allow the same kube context",
            "Added: fe80::1 router",
            "Removed: 6.6.6.6 bank.example.com",
            "Changed, too large to compare",
        ] {
            assert_eq!(told(fine), None, "{fine}");
        }
        let bank = told("Added: 127.0.0.1 a\nAdded: 6.6.6.6 bank.example.com").unwrap();
        assert_eq!(bank.0, "bank.example.com");
        assert!(told("Added: 0.0.0.0 fe3.update.microsoft.com").is_some());
        assert!(told("Added: 2606:4700::1 www.example.com").is_some());
        assert!(told("Added: ::ffff:6.6.6.6 www.example.com").is_some());
        assert!(told("Added: 0.0.0.0 notavg.com").is_none());
    }

    #[test]
    fn startup_items() {
        let day = |n: i64| n * DAY;
        let facts = |sign| Facts {
            sign,
            ..Facts::default()
        };
        let e = ev(Kind::StartupAdded, "");
        let told = |path: &str, sign, seen, created, now| {
            let when = (seen, created, Some(day(100)));
            unsafe_item(&e, path, &facts(sign), when, now).map(|f| f.level)
        };
        let now = day(200);
        let new = Some(now - 60);
        let normal = r"C:\Program Files\Tool\tool.exe";
        let temp = r"C:\Users\u\AppData\Local\Temp\a\x.exe";
        assert_eq!(
            told(normal, Sign::None, 0, new, now),
            Some(Level::Suspicious)
        );
        assert_eq!(
            told(temp, Sign::Bad, now - 60, new, now),
            Some(Level::Dangerous)
        );
        // Its file says that it is old, which anybody can write into it.
        assert!(told(temp, Sign::None, 0, Some(day(3)), now).is_some());
        assert_eq!(told(normal, Sign::Valid, 0, new, now), None);
        assert_eq!(told(normal, Sign::Unknown, 0, new, now), None);
        // It has been here for a month, and the user lets it start by itself now.
        assert_eq!(told(normal, Sign::None, day(170), new, now), None);
        // In the first days only a file that is new too.
        let first = day(101);
        assert_eq!(told(normal, Sign::None, 0, Some(day(3)), first), None);
        assert_eq!(told(normal, Sign::None, 0, None, first), None);
        assert!(told(normal, Sign::None, 0, Some(first - 60), first).is_some());
    }

    #[test]
    fn facts_stay_english() {
        let file = Facts {
            sign: Sign::None,
            ..Facts::default()
        };
        let db = Connection::open_in_memory().unwrap();
        let facts = || {
            let kinds = [Kind::StartupAdded, Kind::ServiceAdded, Kind::DriverAdded];
            let found = kinds.map(|kind| {
                let when = (0, Some(1000), None);
                unsafe_item(&ev(kind, ""), r"C:\Temp\x.exe", &file, when, 1000)
            });
            let lines = "Added: 0.0.0.0 update.microsoft.com";
            let slept = "Meanwhile: the PC was falling asleep or waking up";
            let more = [
                hosts(&db, &ev(Kind::Hosts, lines)),
                restart(&db, &ev(Kind::Unexpected, slept)),
                health(&db, &ev(Kind::DiskHealth, "The drive reports: errors")),
            ];
            let all = found.into_iter().chain(more);
            all.flat_map(|f| f.unwrap().facts).collect::<Vec<_>>()
        };
        let english = facts();
        assert!(english.contains(&("Leads to".into(), "Nowhere".into())));
        assert_eq!(lang::within(lang::Lang::Long, facts), english);
    }

    #[test]
    fn how_long_a_drive_lasts() {
        let now = day_time(100, 12);
        fn day_time(d: i64, h: i64) -> i64 {
            d * DAY + h * 3600
        }
        let week = |free: &dyn Fn(i64) -> u64| -> Vec<_> {
            let hours = (0..=6 * 24).rev();
            hours
                .map(|h| (now - h * 3600, free(6 * 24 - h) * GB / 100, 500 * GB))
                .collect()
        };
        let left = |rows: &[(i64, u64, u64)]| days_left(rows, now);
        // 10 GB a day, 100 GB left at the end.
        let steady = week(&|h| (16_000 - 1000 * h as u64 / 24).max(1));
        assert_eq!(left(&steady), Some(10));
        // One download of 100 GB, and nothing else.
        assert_eq!(left(&week(&|h| if h < 70 { 15_000 } else { 5_000 })), None);
        // It was filled for days, and that is over.
        assert_eq!(
            left(&week(&|h| 16_000 - 1000 * (h as u64 / 24).min(2))),
            None
        );
        // It goes up and down.
        assert_eq!(left(&week(&|h| 9000 + 500 * (h as u64 / 24 % 2))), None);
        // Only known since yesterday.
        assert_eq!(left(&steady[120..]), None);
        assert_eq!(left(&[]), None);

        let state = |rows: &[(i64, u64, u64)], name: &str| {
            let mut f = Found::new(Cause::DiskFull, "v", name, now);
            full(rows, name, now, &mut f).then_some((f.level, f.facts.len()))
        };
        let row = |free: u64, total: u64| [(now, free * GB / 10, total * GB)];
        assert_eq!(
            state(&row(80, 500), "D: Data"),
            Some((Level::Suspicious, 0))
        );
        assert_eq!(state(&row(120, 500), "D: Data"), None);
        // 5% of a very large drive is much.
        assert_eq!(state(&row(1500, 8000), "D: Data"), None);
        assert_eq!(state(&row(3, 15), "R: Recovery"), None);
        // 100 GB of 500 GB left, 20 GB a day.
        let fast = week(&|h| 22_000 - 2000 * h as u64 / 24);
        assert_eq!(state(&fast, "D: Data"), Some((Level::Look, 1)));
        assert_eq!(state(&steady, "D: Data"), None);
    }
}
