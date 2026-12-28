//! Crashes, hangs, start, shutdown and sleep, from the Windows logs. E5.
//!
//! Any program can write to the Application log under any name, so what is read here is as little
//! trusted as a file of a stranger. Which program crashed is private: no name may appear in an
//! error or in the output of a test.
//!
//! What was read last is the number and the time of a record, in `baseline`. A bookmark of
//! Windows would not do: a log that was cleared counts from 1 again.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{Owned, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, HANDLE};
use windows::Win32::System::EventLog::{
    EvtClose, EvtCreateBookmark, EvtCreateRenderContext, EvtNext, EvtQuery, EvtQueryChannelPath,
    EvtQueryForwardDirection, EvtQueryReverseDirection, EvtRender, EvtRenderContextUser,
    EvtRenderContextValues, EvtRenderEventValues, EvtSeek, EvtSeekRelativeToBookmark,
    EvtSeekStrict, EvtSubscribe, EvtSubscribeToFutureEvents, EvtVarTypeBoolean, EvtVarTypeFileTime,
    EvtVarTypeHexInt32, EvtVarTypeHexInt64, EvtVarTypeString, EvtVarTypeUInt16, EvtVarTypeUInt32,
    EvtVarTypeUInt64, EVT_HANDLE, EVT_VARIANT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};

use super::watch::{Ctx, Source, Sources};
use super::{Event, Kind, Who};
use crate::apps::{clean, MAX_NAME};
use crate::recorder::Shared;

/// Records of one scan. The next one follows at once.
const MAX_RECORDS: usize = 500;
/// Characters of one field.
const MAX_FIELD: usize = 1024;
/// A record is at most 64 KB; as values it takes a bit more.
const MAX_VALUES: usize = 1 << 20;
/// How long before a shutdown somebody asked for it, in seconds.
const ASKED: i64 = 600;
/// Seconds between 1601 and 1970.
const TO_UNIX: i64 = 11_644_473_600;

struct Log {
    /// The name in `baseline`.
    src: &'static str,
    name: &'static str,
    /// Always provider and number: others use the same numbers for other things.
    query: &'static str,
}

// lang: no
const APPLICATION: Log = Log {
    src: "log-app",
    name: "Application",
    query: "*[System[(Provider[@Name='Application Error'] and EventID=1000) or \
            (Provider[@Name='Application Hang'] and EventID=1002)]]",
};
/// Kernel-Power 107 also says that the PC woke up, but with the time it fell asleep. Kernel-Power
/// 506 and 507 are sleep and wake on PCs with Modern Standby.
const SYSTEM: Log = Log {
    src: "log-sys",
    name: "System",
    query: "*[System[(Provider[@Name='Microsoft-Windows-Kernel-General'] and \
            (EventID=12 or EventID=13)) or \
            (Provider[@Name='User32'] and EventID=1074) or \
            (Provider[@Name='Microsoft-Windows-Kernel-Power'] and \
            (EventID=41 or EventID=42 or EventID=506 or EventID=507)) or \
            (Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1)]]",
};

/// The Application and the System log.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    let watch = |log| LogWatch {
        log,
        signal: None,
        feed: None,
    };
    vec![Box::new(watch(&APPLICATION)), Box::new(watch(&SYSTEM))]
}

/// A handle of the event log.
struct Evt(EVT_HANDLE);

impl Drop for Evt {
    fn drop(&mut self) {
        // SAFETY: owned here and closed only here.
        let _ = unsafe { EvtClose(self.0) };
    }
}

impl Evt {
    /// The next record, up to `N` of them. Empty at the end.
    fn next<const N: usize>(&self) -> Result<Vec<Evt>> {
        let (mut all, mut n) = ([0; N], 0);
        // SAFETY: the array takes `N` handles, and the first `n` are owned from here on.
        match unsafe { EvtNext(self.0, &mut all, 0, 0, &mut n) } {
            Ok(()) => Ok(all[..n as usize]
                .iter()
                .map(|&h| Evt(EVT_HANDLE(h)))
                .collect()),
            Err(e) if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
}

struct LogWatch {
    log: &'static Log,
    signal: Option<Owned<HANDLE>>,
    /// Signals each new record. The records are read by a query of their own, because a scan that
    /// is not stored has to see them again.
    feed: Option<Evt>,
}

impl LogWatch {
    fn try_arm(&mut self) -> Result<HANDLE> {
        let signal = match &self.signal {
            Some(s) => **s,
            None => {
                // SAFETY: the new handle is owned here and nowhere else.
                let new = unsafe { Owned::new(CreateEventW(None, true, false, PCWSTR::null())?) };
                **self.signal.insert(new)
            }
        };
        // Before the records are taken, so that one that comes meanwhile signals again.
        // SAFETY: the handle is open.
        unsafe { ResetEvent(signal) }?;
        if let Some(feed) = self.feed.take() {
            // It signals again only after it was emptied. It fails if the log service has started
            // anew. The limit is for a program that writes without a pause.
            for _ in 0..1000 {
                match feed.next::<64>() {
                    Ok(all) if all.is_empty() => break,
                    Ok(_) => {}
                    Err(_) => return self.subscribe(signal),
                }
            }
            self.feed = Some(feed);
            return Ok(signal);
        }
        self.subscribe(signal)
    }

    fn subscribe(&mut self, signal: HANDLE) -> Result<HANDLE> {
        let (name, query) = (HSTRING::from(self.log.name), HSTRING::from(self.log.query));
        let how = EvtSubscribeToFutureEvents.0;
        // SAFETY: the texts live until the call returns, and `signal` as long as `self`.
        let feed =
            unsafe { EvtSubscribe(None, Some(signal), &name, &query, None, None, None, how) }?;
        self.feed = Some(Evt(feed));
        Ok(signal)
    }
}

impl Source for LogWatch {
    const SETTLE: Duration = Duration::from_secs(1);

    fn arm(&mut self) -> Vec<HANDLE> {
        self.try_arm().into_iter().collect()
    }

    fn scan(&mut self, ctx: &mut Ctx) -> Result<Vec<Event>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(i64::MAX, |d| d.as_secs() as i64);
        let src = self.log.src;
        let last = match ctx.get(src, "seen").and_then(Mark::parse) {
            Some(last) => last,
            // The first run tells the present start of Windows and what came after it.
            None => before_start(self.log)?,
        };
        let (records, end, more) = read(self.log, last, MAX_RECORDS)?;
        if ctx.get(src, "seen") != Some(&end.to_text()) {
            ctx.set(src, "seen", end.to_text());
        }
        if more {
            ctx.again(Duration::ZERO);
        }
        let mut asked = ctx.get(src, "asked").and_then(Asked::parse);
        let evs = events(&records, &mut asked, now);
        let asked = asked.map_or(String::new(), |a| format!("{}\n{}", a.t, a.lines));
        if ctx.get(src, "asked").unwrap_or("") != asked {
            ctx.set(src, "asked", asked);
        }
        Ok(evs)
    }
}

/// A place in a log: number and time (100 ns since 1601) of a record.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Mark {
    id: u64,
    time: u64,
}

impl Mark {
    fn parse(text: &str) -> Option<Mark> {
        let (id, time) = text.split_once(' ')?;
        Some(Mark {
            id: id.parse().ok()?,
            time: time.parse().ok()?,
        })
    }

    fn to_text(self) -> String {
        format!("{} {}", self.id, self.time)
    }

    /// Numbers go up, but begin again in a log that was cleared. Times go up, unless the clock
    /// was set back.
    fn before(self, other: Mark) -> bool {
        other.id > self.id || other.time > self.time
    }
}

fn query(log: &Log, reverse: bool) -> Result<Evt> {
    let direction = if reverse {
        EvtQueryReverseDirection
    } else {
        EvtQueryForwardDirection
    };
    let how = EvtQueryChannelPath.0 | direction.0;
    // SAFETY: the texts live until the call returns.
    unsafe {
        EvtQuery(
            None,
            &HSTRING::from(log.name),
            &HSTRING::from(log.query),
            how,
        )
    }
    .map(Evt)
}

/// The place of the last record from before the present start of Windows. Nothing, which is the
/// beginning of the log, if there is none: the log was cleared since.
fn before_start(log: &Log) -> Result<Mark> {
    let mut reader = Reader::new()?;
    // One at a time and one that cannot be read is passed over, as in `read`.
    let mut older = |log, than: &dyn Fn(&Record) -> bool| -> Result<Option<Record>> {
        let all = query(log, true)?;
        while let Some(record) = all.next::<1>()?.first() {
            if let Some(r) = reader.read(record).filter(than) {
                return Ok(Some(r));
            }
        }
        Ok(None)
    };
    let is_start = |r: &Record| {
        let evs = events(std::slice::from_ref(r), &mut None, i64::MAX);
        evs.iter().any(|e| e.kind == Kind::Start)
    };
    let Some(start) = older(&SYSTEM, &is_start)? else {
        return Ok(Mark::default());
    };
    let before = older(log, &|r| r.mark.time < start.mark.time)?;
    Ok(before.map_or(Mark::default(), |r| r.mark))
}

/// The records after `last`, oldest first and at most `max`, the place where they end, and
/// whether there may be more.
fn read(log: &Log, last: Mark, max: usize) -> Result<(Vec<Record>, Mark, bool)> {
    let mut reader = Reader::new()?;
    let mut all = query(log, false)?;
    // Without this the whole log would be read each time. If that record is not there any more,
    // or its number belongs to another one, it is.
    if last != Mark::default() {
        let found = seek(&all, log, last.id).is_ok()
            && all
                .next::<1>()?
                .first()
                .and_then(|r| reader.read(r))
                .is_some_and(|r| r.mark == last);
        if !found {
            all = query(log, false)?;
        }
    }
    let (mut out, mut end) = (Vec::new(), last);
    while out.len() < max {
        // One at a time: the ones that are taken and not read would be missing in no other way.
        let next = all.next::<1>()?;
        let Some(record) = next.first() else {
            return Ok((out, end, false));
        };
        if let Some(r) = reader.read(record).filter(|r| last.before(r.mark)) {
            end = r.mark;
            out.push(r);
        }
    }
    Ok((out, end, true))
}

fn seek(all: &Evt, log: &Log, id: u64) -> Result<()> {
    let xml = HSTRING::from(format!(
        // lang: no
        "<BookmarkList><Bookmark Channel='{}' RecordId='{id}' IsCurrent='true'/></BookmarkList>",
        log.name
    ));
    let how = EvtSeekRelativeToBookmark.0 | EvtSeekStrict.0;
    // SAFETY: both handles are open, and the text lives until the call returns.
    unsafe {
        let mark = Evt(EvtCreateBookmark(&xml)?);
        EvtSeek(all.0, 0, Some(mark.0), None, how)
    }
}

/// The fields that are used, by their names. The first three are for `Record` itself.
const FIELDS: [&str; 24] = [
    "Event/System/EventID",
    "Event/System/EventRecordID",
    "Event/System/TimeCreated/@SystemTime",
    "AppName",
    "AppPath",
    "ModuleName",
    "ExceptionCode",
    "ProcessId",
    "ProcessCreationTime",
    "ExeFileName",
    "StartTime",
    "param1",
    "param3",
    "param4",
    "param5",
    "param6",
    "BugcheckCode",
    "PowerButtonTimestamp",
    "SleepInProgress",
    "TargetState",
    "EffectiveState",
    "MajorVersion",
    "BuildVersion",
    "QfeVersion",
];

#[derive(Clone, Debug, Default)]
struct Record {
    number: u16,
    mark: Mark,
    /// Values by name, and all of them in their order. Records of older versions of Windows have
    /// no names.
    named: Vec<(&'static str, String)>,
    placed: Vec<String>,
}

impl Record {
    /// Empty if there is none.
    fn get(&self, name: &str, place: Option<usize>) -> &str {
        let named = self.named.iter().find(|(n, _)| *n == name).map(|(_, v)| v);
        let placed = || self.placed.get(place?);
        named.or_else(placed).map_or("", String::as_str)
    }

    fn unix(&self) -> i64 {
        (self.mark.time / 10_000_000) as i64 - TO_UNIX
    }
}

struct Reader {
    fields: Evt,
    all: Evt,
    buffer: Vec<EVT_VARIANT>,
}

impl Reader {
    fn new() -> Result<Reader> {
        let paths = FIELDS.map(|f| {
            HSTRING::from(match f.starts_with("Event/") {
                true => f.into(),
                false => format!("Event/EventData/Data[@Name='{f}']"),
            })
        });
        let paths = paths.each_ref().map(|p| PCWSTR(p.as_ptr()));
        // SAFETY: the texts live until the calls return.
        unsafe {
            Ok(Reader {
                fields: Evt(EvtCreateRenderContext(
                    Some(&paths),
                    EvtRenderContextValues.0,
                )?),
                all: Evt(EvtCreateRenderContext(None, EvtRenderContextUser.0)?),
                buffer: vec![EVT_VARIANT::default(); 256],
            })
        }
    }

    /// `None`: it cannot be read, and never will.
    fn read(&mut self, record: &Evt) -> Option<Record> {
        let values = self.values(record, false)?;
        let (system, data) = values.split_at_checked(3)?;
        let number = |i: usize| system[i].as_ref()?.parse().ok();
        let mark = Mark {
            id: number(1)?,
            time: number(2)?,
        };
        let named = FIELDS[3..].iter().zip(data);
        let named = named.filter_map(|(&n, v)| Some((n, v.clone()?))).collect();
        Some(Record {
            number: number(0)?.try_into().ok()?,
            mark,
            named,
            placed: self
                .values(record, true)
                .unwrap_or_default()
                .into_iter()
                .map(Option::unwrap_or_default)
                .collect(),
        })
    }

    /// The values as text. `None` for one that is not there or of a type we have no use for.
    fn values(&mut self, record: &Evt, all: bool) -> Option<Vec<Option<String>>> {
        let context = if all { self.all.0 } else { self.fields.0 };
        let how = EvtRenderEventValues.0;
        let (mut used, mut count) = (0, 0);
        for _ in 0..2 {
            let size = std::mem::size_of_val(&self.buffer[..]);
            let to = Some(self.buffer.as_mut_ptr().cast());
            // SAFETY: the buffer has `size` bytes and the alignment of the values.
            let done = unsafe {
                EvtRender(
                    Some(context),
                    record.0,
                    how,
                    size as u32,
                    to,
                    &mut used,
                    &mut count,
                )
            };
            match done {
                Ok(()) => {
                    let values = self.buffer.get(..count as usize)?;
                    return Some(values.iter().map(text).collect());
                }
                Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
                    let need = used as usize;
                    if need > MAX_VALUES {
                        return None;
                    }
                    let n = need.div_ceil(size_of::<EVT_VARIANT>());
                    self.buffer.resize(n, EVT_VARIANT::default());
                }
                Err(_) => return None,
            }
        }
        None
    }
}

fn text(v: &EVT_VARIANT) -> Option<String> {
    let kind = |k: windows::Win32::System::EventLog::EVT_VARIANT_TYPE| v.Type == k.0 as u32;
    // SAFETY: `Type` says which of the values it is. A text ends with a zero and is in the buffer.
    // Lists have another type (128 is added).
    unsafe {
        let v = &v.Anonymous;
        Some(if kind(EvtVarTypeString) {
            if v.StringVal.is_null() {
                return Some(String::new());
            }
            let wide = v.StringVal.as_wide();
            String::from_utf16_lossy(&wide[..wide.len().min(MAX_FIELD)])
        } else if kind(EvtVarTypeUInt16) {
            v.UInt16Val.to_string()
        } else if kind(EvtVarTypeUInt32) {
            v.UInt32Val.to_string()
        } else if kind(EvtVarTypeUInt64) || kind(EvtVarTypeFileTime) {
            v.UInt64Val.to_string()
        } else if kind(EvtVarTypeHexInt32) {
            format!("{:x}", v.UInt32Val)
        } else if kind(EvtVarTypeHexInt64) {
            format!("{:x}", v.UInt64Val)
        } else if kind(EvtVarTypeBoolean) {
            u8::from(v.BooleanVal.as_bool()).to_string()
        } else {
            return None;
        })
    }
}

/// Who asked for a shutdown, until it comes.
#[derive(Clone, PartialEq, Debug)]
struct Asked {
    t: i64,
    lines: String,
}

impl Asked {
    fn parse(text: &str) -> Option<Asked> {
        let (t, lines) = text.split_once('\n')?;
        Some(Asked {
            t: t.parse().ok()?,
            lines: lines.into(),
        })
    }
}

/// What the records say, in their order. No event begins after `now`: the clock may have been
/// wrong when the record was written.
fn events(records: &[Record], asked: &mut Option<Asked>, now: i64) -> Vec<Event> {
    let mut crashed = HashSet::new();
    let mut out = Vec::new();
    for r in records {
        let t = r.unix().min(now);
        let mut windows = |kind, detail: String| {
            out.push(Event {
                t,
                until: t,
                kind,
                who: Who::Nobody,
                key: String::new(),
                subject: "Windows".into(), // lang: no
                detail,
                n: 1,
            });
        };
        // Powered off with "Fast startup" Windows only sleeps, but for the user it was shut down.
        const OFF: &str = "6";
        const HIBERNATE: &str = "5";
        let off = r.get("TargetState", None) == OFF;
        match r.number {
            1000 | 1002 => {
                // Windows notes some crashes twice.
                let id = ["ProcessId", "ProcessCreationTime"].map(|f| r.get(f, None).to_owned());
                let twice = !id[0].is_empty() && !crashed.insert((r.number, id));
                out.extend((!twice).then(|| crash(r, t)).flatten());
            }
            1074 => {
                *asked = Some(Asked {
                    t,
                    lines: who_asked(r),
                });
            }
            12 => windows(Kind::Start, String::new()),
            1 if off => windows(Kind::Start, String::new()),
            1 | 507 => windows(Kind::Wake, String::new()),
            13 => windows(Kind::Shutdown, answer(asked, t)),
            42 if off => windows(Kind::Shutdown, answer(asked, t)),
            42 if r.get("EffectiveState", None) == HIBERNATE => {
                windows(Kind::Sleep, "Type: hibernation".into()); // lang: no
            }
            42 | 506 => windows(Kind::Sleep, String::new()),
            41 => windows(Kind::Unexpected, unexpected(r)),
            _ => {}
        }
    }
    out
}

fn answer(asked: &mut Option<Asked>, t: i64) -> String {
    let asked = asked.take().filter(|a| (-60..=ASKED).contains(&(t - a.t)));
    asked.map_or(String::new(), |a| a.lines)
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Lines `Label: value` for what is known.
fn lines(all: &[(&str, &str)]) -> String {
    let all = all.iter().map(|(label, v)| (label, clean(v, 512)));
    let all = all.filter(|(_, v)| !v.is_empty());
    let all: Vec<_> = all.map(|(label, v)| format!("{label}: {v}")).collect();
    all.join("\n")
}

/// `None`: it does not say which program.
fn crash(r: &Record, t: i64) -> Option<Event> {
    let hang = r.number == 1002;
    let name = r.get("AppName", Some(0));
    let path = match hang {
        true => r.get("ExeFileName", Some(5)),
        false => r.get("AppPath", Some(10)),
    };
    let subject = [file_name(path), name].map(|s| clean(s, MAX_NAME));
    let subject = subject.into_iter().find(|s| !s.is_empty())?;
    let full = path.contains('\\');
    // lang: no
    let detail = if hang {
        lines(&[("File", path)])
    } else {
        let code = r.get("ExceptionCode", Some(6)).trim_start_matches("0x");
        let code = u32::from_str_radix(code, 16).map(|c| format!("0x{c:08X}"));
        lines(&[
            ("File", path),
            ("Failed in", r.get("ModuleName", Some(3))),
            ("Error code", &code.unwrap_or_default()),
        ])
    };
    Some(Event {
        t,
        until: t,
        kind: if hang { Kind::Hang } else { Kind::Crash },
        who: if full {
            Who::Path(path.into())
        } else {
            Who::Nobody
        },
        key: if full { path } else { &subject }.to_lowercase(),
        subject,
        detail,
        n: 1,
    })
}

/// From `User32` 1074. The names of the PC and of the user are left out.
fn who_asked(r: &Record) -> String {
    // "C:\Windows\a.exe (NAME-OF-PC)"
    let program = r.get("param1", Some(0));
    let program = match program.rsplit_once(" (") {
        Some((path, _)) if program.ends_with(')') => path,
        _ => program,
    };
    // Without a reason Windows says "Other (Unplanned)".
    let reason = match r.get("param4", Some(3)) {
        "0x0" => "",
        _ => r.get("param3", Some(2)),
    };
    // lang: no
    lines(&[
        ("Asked for by", file_name(program)),
        ("Type", r.get("param5", Some(4))),
        ("Reason", reason),
        ("Comment", r.get("param6", Some(5))),
    ])
}

/// From Kernel-Power 41, which Windows writes when it starts again.
fn unexpected(r: &Record) -> String {
    let set = |name| !matches!(r.get(name, None), "" | "0");
    let code = r.get("BugcheckCode", None).parse::<u32>().unwrap_or(0);
    let code = (code != 0).then(|| format!("0x{code:08X}"));
    // lang: no
    let button = set("PowerButtonTimestamp").then_some("was held down");
    let sleep = set("SleepInProgress").then_some("the PC was falling asleep or waking up");
    lines(&[
        ("Error code of Windows", code.as_deref().unwrap_or("")),
        ("Power button", button.unwrap_or("")),
        ("Meanwhile", sleep.unwrap_or("")),
        ("Noticed", "when Windows started again"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{on_db, store, test_writer};
    use crate::recorder::in_child;
    use std::collections::BTreeMap;
    use std::time::Instant;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

    const NOW: i64 = 1_800_000_000;

    /// A record at a Unix time, with fields by name.
    fn named(number: u16, t: i64, fields: &[(&'static str, &str)]) -> Record {
        let time = ((t + TO_UNIX) * 10_000_000) as u64;
        Record {
            number,
            mark: Mark { id: 1, time },
            named: fields.iter().map(|&(n, v)| (n, v.to_owned())).collect(),
            placed: Vec::new(),
        }
    }

    fn placed(number: u16, fields: &[&str]) -> Record {
        let placed = fields.iter().map(|v| v.to_string()).collect();
        Record {
            placed,
            ..named(number, 100, &[])
        }
    }

    fn one(r: Record) -> Event {
        let mut evs = events(&[r], &mut None, NOW);
        assert_eq!(evs.len(), 1);
        evs.remove(0)
    }

    #[test]
    fn crashes_and_hangs() {
        let path = r"C:\Tools\Ünit 1\App.exe";
        let e = one(named(
            1000,
            100,
            &[
                ("AppName", "App.exe"),
                ("AppPath", path),
                ("ModuleName", "ntdll.dll"),
                ("ExceptionCode", "c0000005"),
            ],
        ));
        assert_eq!((e.kind, e.t, e.until, e.n), (Kind::Crash, 100, 100, 1));
        assert_eq!(
            (e.who, e.subject.as_str()),
            (Who::Path(path.into()), "App.exe")
        );
        assert_eq!(e.key, r"c:\tools\ünit 1\app.exe");
        let want = format!("File: {path}\nFailed in: ntdll.dll\nError code: 0xC0000005");
        assert_eq!(e.detail, want);
        // Without names, as older versions of Windows write it.
        let old = [
            "App.exe",
            "1.0",
            "0",
            "ntdll.dll",
            "1",
            "0",
            "c0000005",
            "0",
            "1",
            "2",
            path,
        ];
        assert_eq!(one(placed(1000, &old)).detail, want);
        let e = one(placed(1002, &["App.exe", "1.0", "1", "2", "3", path, "x"]));
        assert_eq!((e.kind, e.subject.as_str()), (Kind::Hang, "App.exe"));
        assert_eq!(e.detail, format!("File: {path}"));
        // Half of it, and none of it.
        let e = one(placed(1000, &["App.exe"]));
        assert_eq!(
            (e.who, e.key.as_str(), e.detail.as_str()),
            (Who::Nobody, "app.exe", "")
        );
        let mut none = vec![placed(1000, &[]), placed(1002, &["", "", "\u{202E}\n"])];
        none.push(placed(1000, &["\0", "", "", "x.dll", "", "", "not hex"]));
        none.push(named(4711, 100, &[]));
        assert!(events(&none, &mut None, NOW).is_empty());
        // A name to deceive is cleaned, and a clock that was wrong is no reason for the future.
        let e = one(named(
            1000,
            NOW + 500,
            &[("AppName", "a\u{202E}gpj.exe\nFile: x")],
        ));
        assert_eq!((e.subject.as_str(), e.t), ("agpj.exe File: x", NOW));
        assert_eq!(e.detail, "");
    }

    #[test]
    fn a_crash_that_is_noted_twice() {
        let r = |number, pid| {
            let all = [
                ("AppName", "a.exe"),
                ("ProcessId", pid),
                ("ProcessCreationTime", "9"),
            ];
            named(number, 100, &all)
        };
        let all = [
            r(1000, "1"),
            r(1000, "1"),
            r(1000, "2"),
            r(1002, "1"),
            r(1000, ""),
            r(1000, ""),
        ];
        assert_eq!(events(&all, &mut None, NOW).len(), 5);
    }

    fn kinds(evs: &[Event]) -> Vec<(Kind, i64, &str)> {
        evs.iter()
            .map(|e| (e.kind, e.t, e.detail.as_str()))
            .collect()
    }

    #[test]
    fn a_shutdown_says_who_asked() {
        let ask = |t, program: &str, kind: &str| {
            named(
                1074,
                t,
                &[
                    ("param1", program),
                    ("param3", "Other (Unplanned)"),
                    ("param4", "0x0"),
                    ("param5", kind),
                    ("param6", ""),
                ],
            )
        };
        let mut asked = None;
        let menu = r"C:\Program Files (x86)\Menu.exe (MY-PC)";
        let all = [
            ask(1000, menu, "restart"),
            named(13, 1030, &[]),
            named(12, 1060, &[]),
            // Nobody asked, or it was called off long ago.
            named(13, 2000, &[]),
            ask(3000, menu, "power off"),
            named(13, 3601, &[]),
        ];
        let evs = events(&all, &mut asked, NOW);
        let who = "Asked for by: Menu.exe\nType: restart";
        let want = [
            (Kind::Shutdown, 1030, who),
            (Kind::Start, 1060, ""),
            (Kind::Shutdown, 2000, ""),
            (Kind::Shutdown, 3601, ""),
        ];
        assert_eq!(kinds(&evs), want);
        assert_eq!(asked, None);
        // The last one counts, and it is kept for the next scan.
        let mut other = ask(4100, r"\\?\C:\Windows\Update.exe", "restart");
        other.named[1].1 = "Security\nfix".into();
        other.named[2].1 = "0x80020010".into();
        other.named[4].1 = "Soon".into();
        assert!(events(&[ask(4000, menu, "x"), other], &mut asked, NOW).is_empty());
        let text = format!(
            "{}\n{}",
            asked.as_ref().unwrap().t,
            asked.as_ref().unwrap().lines
        );
        assert_eq!(Asked::parse(&text), asked);
        let evs = events(&[named(13, 4200, &[])], &mut asked, NOW);
        let want = "Asked for by: Update.exe\nType: restart\nReason: Security fix\nComment: Soon";
        assert_eq!(evs[0].detail, want);
        let old = placed(
            1074,
            &[
                "C:\\a.exe (PC)",
                "PC",
                "Why",
                "0x1",
                "restart",
                "",
                "PC\\me",
            ],
        );
        assert_eq!(
            who_asked(&old),
            "Asked for by: a.exe\nType: restart\nReason: Why"
        );
    }

    /// [Q2] As in the records of October 2026 on the PC this was made on: 14 times it was shut
    /// down with "Fast startup", which Windows notes as a sleep with target 6.
    #[test]
    fn sleep_and_fast_startup() {
        let power = |number, t, target, effective| {
            let all = [("TargetState", target), ("EffectiveState", effective)];
            named(number, t, &all)
        };
        let mut asked = Some(Asked {
            t: 90,
            lines: "Type: power off".into(),
        });
        let all = [
            power(42, 100, "6", "5"),
            power(1, 900, "6", "5"),
            power(42, 1000, "4", "4"),
            power(1, 1900, "4", "4"),
            power(42, 2000, "5", "5"),
            power(1, 2900, "5", "5"),
            named(506, 3000, &[]),
            named(507, 3900, &[]),
        ];
        let want = [
            (Kind::Shutdown, 100, "Type: power off"),
            (Kind::Start, 900, ""),
            (Kind::Sleep, 1000, ""),
            (Kind::Wake, 1900, ""),
            (Kind::Sleep, 2000, "Type: hibernation"),
            (Kind::Wake, 2900, ""),
            (Kind::Sleep, 3000, ""),
            (Kind::Wake, 3900, ""),
        ];
        assert_eq!(kinds(&events(&all, &mut asked, NOW)), want);
    }

    #[test]
    fn an_unexpected_shutdown() {
        let none = [
            ("BugcheckCode", "0"),
            ("PowerButtonTimestamp", "0"),
            ("SleepInProgress", "0"),
        ];
        let noticed = "Noticed: when Windows started again";
        let e = one(named(41, 100, &none));
        assert_eq!((e.kind, e.detail.as_str()), (Kind::Unexpected, noticed));
        assert_eq!(one(named(41, 100, &[])).detail, noticed);
        let all = [
            ("BugcheckCode", "159"),
            ("PowerButtonTimestamp", "13"),
            ("SleepInProgress", "4"),
        ];
        assert_eq!(
            one(named(41, 100, &all)).detail,
            format!(
                "Error code of Windows: 0x0000009F\nPower button: was held down\n\
                 Meanwhile: the PC was falling asleep or waking up\n{noticed}"
            )
        );
    }

    #[test]
    fn what_is_stored_is_the_same_in_every_language() {
        let crash = [
            ("AppPath", r"C:\a.exe"),
            ("ModuleName", "b.dll"),
            ("ExceptionCode", "c0000005"),
        ];
        let asked = [
            ("param1", "a.exe"),
            ("param3", "Why"),
            ("param4", "0x1"),
            ("param5", "restart"),
            ("param6", "Soon"),
        ];
        let lost = [
            ("BugcheckCode", "159"),
            ("PowerButtonTimestamp", "13"),
            ("SleepInProgress", "4"),
        ];
        let lines = crate::events::stored_lines(|| {
            [
                one(named(1000, 100, &crash)).detail,
                who_asked(&named(1074, 100, &asked)),
                unexpected(&named(41, 100, &lost)),
            ]
            .join("\n")
        });
        assert_eq!(lines.lines().count(), 3 + 4 + 4, "{lines}");
        assert_eq!(
            crate::events::stored_lines(|| "Type: hibernation".into()),
            "Type: hibernation"
        );
    }

    #[test]
    fn places_in_a_log() {
        let m = |id, time| Mark { id, time };
        assert!(m(5, 100).before(m(6, 100)) && m(5, 100).before(m(6, 90)));
        assert!(m(5, 100).before(m(1, 101)), "the log was cleared");
        assert!(!m(5, 100).before(m(5, 100)) && !m(5, 100).before(m(4, 99)));
        assert!(m(0, 0).before(m(1, 1)));
        assert_eq!(Mark::parse(&m(5, u64::MAX).to_text()), Some(m(5, u64::MAX)));
        for bad in ["", "5", "5 ", " 5", "x 5", "-1 5"] {
            assert_eq!(Mark::parse(bad), None);
        }
    }

    /// 328 crashes of one program in 14 days, and other programs between them.
    #[test]
    fn crashes_of_two_weeks_are_few_rows() {
        let (shared, dir, thread) = test_writer("winlog-rows");
        let start = NOW - 14 * 86_400;
        let all: Vec<_> = (0..391)
            .map(|i| {
                let path = if i % 6 == 0 { r"C:\b.exe" } else { r"C:\a.exe" };
                named(1000, start + i * 3000, &[("AppPath", path)])
            })
            .collect();
        let evs = events(&all, &mut None, NOW);
        assert_eq!(evs.len(), 391);
        let rows = on_db(&shared, move |c| {
            store::put(c, &evs).unwrap();
            store::page(c, &store::Filter::default(), None, 1000).unwrap()
        })
        .unwrap();
        assert_eq!(rows.iter().map(|r| r.ev.n).sum::<u32>(), 391);
        let a = rows.iter().filter(|r| r.ev.subject == "a.exe").count();
        assert!(a <= 15, "{a}");
        let stop = crate::recorder::WriterMsg::Stop;
        shared.writer.get().unwrap().send(stop).unwrap();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every record of a log there is.
    fn all(log: &Log) -> Vec<Record> {
        read(log, Mark::default(), usize::MAX).unwrap().0
    }

    /// The real logs, read only. The System log of every PC has starts in it.
    #[test]
    fn reads_on_from_any_place() {
        let records = all(&SYSTEM);
        assert!(!records.is_empty());
        let marks: Vec<_> = records.iter().map(|r| r.mark).collect();
        let last = *marks.last().unwrap();
        let after = |mark, max| {
            let (all, end, more) = read(&SYSTEM, mark, max).unwrap();
            (all.iter().map(|r| r.mark).collect::<Vec<_>>(), end, more)
        };
        assert_eq!(after(last, 500), (vec![], last, false));
        let from = marks.len().saturating_sub(5);
        assert_eq!(
            after(marks[from], 500),
            (marks[from + 1..].to_vec(), last, false)
        );
        // In small steps nothing is missing and nothing comes twice.
        let (mut got, mut at) = (vec![marks[from]], marks[from]);
        loop {
            let (next, end, more) = after(at, 2);
            got.extend(next);
            at = end;
            if !more {
                break;
            }
        }
        assert_eq!(got, marks[from..]);
        // The log was cleared, so its numbers are lower and its times later; or the number is
        // that of another record.
        let time = marks[from].time;
        let later: Vec<_> = marks.iter().copied().filter(|m| m.time > time).collect();
        assert_eq!(
            after(
                Mark {
                    id: u64::MAX / 4,
                    time
                },
                500
            )
            .0,
            later
        );
        assert_eq!(after(Mark { id: last.id, time }, 500).0, later);
        assert!(records.iter().any(|r| r.number == 12));
    }

    fn watches() -> Vec<LogWatch> {
        let new = |log| LogWatch {
            log,
            signal: None,
            feed: None,
        };
        [&APPLICATION, &SYSTEM].map(new).into()
    }

    #[test]
    fn the_first_run_begins_at_the_start_of_windows() {
        let mut ctx = Ctx::default();
        let system = all(&SYSTEM);
        let start = system.iter().rfind(|r| r.number == 12).unwrap().unix();
        for w in &mut watches() {
            assert_eq!(w.arm().len(), 1);
            // What cannot be understood is a first run as well.
            for seen in [None, Some("?")] {
                if let Some(seen) = seen {
                    ctx.set(w.log.src, "seen", seen.into());
                }
                let mut evs = w.scan(&mut ctx).unwrap();
                for _ in 0..5 {
                    evs.extend(w.scan(&mut ctx).unwrap());
                }
                assert!(evs.iter().all(|e| e.t >= start), "{}", w.log.name);
                let starts = evs.iter().filter(|e| e.kind == Kind::Start).count();
                assert_eq!(starts, usize::from(w.log.src == "log-sys"));
                let seen = ctx.get(w.log.src, "seen").and_then(Mark::parse);
                // It does not come twice. Something else may have been written meanwhile.
                let next = w.scan(&mut ctx).unwrap();
                assert!(seen.is_some() && next.iter().all(|e| e.kind != Kind::Start));
            }
        }
        // The program was off since before the start of Windows before this one, if the log
        // goes back that far.
        let i = system.iter().rposition(|r| r.number == 12).unwrap();
        let Some(i) = system[..i].iter().rposition(|r| r.number == 12) else {
            return;
        };
        let before = i
            .checked_sub(1)
            .map_or(Mark { id: 0, time: 1 }, |i| system[i].mark);
        let mut w = watches().remove(1);
        ctx.set("log-sys", "seen", before.to_text());
        let evs = w.scan(&mut ctx).unwrap();
        assert!(evs.iter().filter(|e| e.kind == Kind::Start).count() >= 2);
        let next = w.scan(&mut ctx).unwrap();
        assert!(next.iter().all(|e| e.kind != Kind::Start));
    }

    #[test]
    fn watching_leaves_no_handles() {
        in_child("events::winlog::tests::handles_after_100_rounds");
    }

    #[test]
    #[ignore] // run by the test above, alone in its process
    fn handles_after_100_rounds() {
        let mut before = 0;
        for i in 0..110 {
            let mut ctx = Ctx::default();
            // Every second time the same ones are armed again.
            for w in &mut watches() {
                assert_eq!(w.arm().len(), 1);
                assert_eq!(w.arm().len(), 1);
                w.scan(&mut ctx).unwrap();
                w.scan(&mut ctx).unwrap();
            }
            let mut n = 0;
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            if i == 19 {
                before = n;
            }
            // Threads of Windows come and go.
            assert!(i < 19 || n <= before + 10, "{before} {n}");
        }
    }

    /// The logs of this PC, read only. Prints counts and times, no names:
    /// `cargo test --release --lib pc_logs -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn pc_logs() {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        let private = || {
            let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = size_of_val(&c) as u32;
            unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), size) }
                .unwrap();
            c.PrivateUsage / 1024
        };
        let memory = private();
        let mut ctx = Ctx::default();
        let mut watches = watches();
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        for round in ["first run", "nothing new"] {
            let begun = Instant::now();
            for w in &mut watches {
                w.arm();
                w.scan(&mut ctx).unwrap();
            }
            println!("arm and scan both logs, {round}: {:.1} ms", ms(begun));
            assert!(ms(begun) < 200.0);
        }
        println!("private bytes: {memory} KB before, {} KB after", private());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        for log in [&APPLICATION, &SYSTEM] {
            let begun = Instant::now();
            let records = all(log);
            println!(
                "{}: all {} records in {:.0} ms",
                log.name,
                records.len(),
                ms(begun)
            );
            let mut count = BTreeMap::new();
            let recent: Vec<_> = records
                .into_iter()
                .filter(|r| r.unix() >= now - 14 * 86_400)
                .collect();
            for r in &recent {
                *count.entry(r.number).or_insert(0) += 1;
            }
            println!("  records of 14 days by number: {count:?}");
            let evs = events(&recent, &mut None, now);
            let mut count = BTreeMap::new();
            for e in &evs {
                *count.entry(e.kind.title()).or_insert(0) += 1;
            }
            println!("  events of 14 days: {count:?}");
            let by = evs
                .iter()
                .filter(|e| e.detail.starts_with("Asked for by"))
                .count();
            println!("  shutdowns with who asked: {by}");
        }
        println!("private bytes at the end: {} KB", private());
    }
}
