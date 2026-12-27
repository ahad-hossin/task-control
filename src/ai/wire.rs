//! The bytes between the translator and the running program.
//!
//! The elevated side reads what any program of the user can send, so nothing here indexes,
//! unwraps or panics: `panic = "abort"` would end the program.
//!
//! Request: version, key (16), tag, fields. Answer: version, status, JSON. Numbers are little
//! endian; a text is its length in bytes (`u16`) and UTF-8; a missing value is a 0, a present one
//! a 1 and the value.

use crate::ai::{About, FlagState, Level, NewFlag, Suggest};
use crate::events::Group;

const VERSION: u8 = 1;
pub const MAX_REQUEST: usize = 8 * 1024;
pub const MAX_ANSWER: usize = 64 * 1024;
/// Longest texts, in characters.
pub const MAX_SEARCH: usize = 200;
pub const MAX_REASON: usize = 600;
pub const MAX_LINE: usize = 200;
pub const MAX_LINES: usize = 5;
pub const MAX_ROWS: u8 = 100;
/// Hex digits of an ID of a startup item, service or driver.
pub const ID_DIGITS: usize = 12;

const GROUPS: [Group; 7] = [
    Group::Apps,
    Group::Privacy,
    Group::Startup,
    Group::Browser,
    Group::Slow,
    Group::Crashes,
    Group::Hardware,
];

/// All that can be asked. `after` is the `next` of the answer before, 0 at the start.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ask {
    Overview,
    Apps {
        search: String,
        running: bool,
        unsigned: bool,
        /// First seen in this many days; 0 for all.
        new_days: u16,
        after: u64,
        /// 1 to `MAX_ROWS`.
        limit: u8,
    },
    App {
        id: u32,
        /// 1, 7 or 30.
        days: u8,
    },
    Startup {
        after: u64,
    },
    Services {
        drivers: bool,
        running: bool,
        search: String,
        after: u64,
    },
    Events {
        group: Option<Group>,
        app: Option<u32>,
        from: i64,
        to: i64,
        after: u64,
    },
    Connections {
        app: Option<u32>,
        after: u64,
    },
    Flags {
        state: Option<FlagState>,
        after: u64,
    },
    Flag(NewFlag),
}

impl Ask {
    /// The number of the variant, on the wire and in the log.
    pub fn tag(&self) -> u8 {
        match self {
            Ask::Overview => 0,
            Ask::Apps { .. } => 1,
            Ask::App { .. } => 2,
            Ask::Startup { .. } => 3,
            Ask::Services { .. } => 4,
            Ask::Events { .. } => 5,
            Ask::Connections { .. } => 6,
            Ask::Flags { .. } => 7,
            Ask::Flag(_) => 8,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Ok,
    /// The user has not decided about this client yet.
    Wait,
    Refused,
    NoKey,
    Busy,
    Bad,
    Failed,
}

impl Status {
    pub const ALL: [Status; 7] = [
        Status::Ok,
        Status::Wait,
        Status::Refused,
        Status::NoKey,
        Status::Busy,
        Status::Bad,
        Status::Failed,
    ];
}

/// `None` for what `decode` would not take, such as a text that is too long.
pub fn encode(key: &[u8; 16], ask: &Ask) -> Option<Vec<u8>> {
    let mut w = Write(vec![VERSION]);
    w.0.extend(key);
    w.u8(ask.tag());
    match ask {
        Ask::Overview => {}
        Ask::Apps {
            search,
            running,
            unsigned,
            new_days,
            after,
            limit,
        } => {
            w.text(search)?;
            w.u8(u8::from(*running));
            w.u8(u8::from(*unsigned));
            w.0.extend(new_days.to_le_bytes());
            w.u64(*after);
            w.u8(*limit);
        }
        Ask::App { id, days } => {
            w.u32(*id);
            w.u8(*days);
        }
        Ask::Startup { after } => w.u64(*after),
        Ask::Services {
            drivers,
            running,
            search,
            after,
        } => {
            w.u8(u8::from(*drivers));
            w.u8(u8::from(*running));
            w.text(search)?;
            w.u64(*after);
        }
        Ask::Events {
            group,
            app,
            from,
            to,
            after,
        } => {
            w.opt(*group, |w, g| w.u8(g as u8));
            w.opt(*app, Write::u32);
            w.0.extend(from.to_le_bytes());
            w.0.extend(to.to_le_bytes());
            w.u64(*after);
        }
        Ask::Connections { app, after } => {
            w.opt(*app, Write::u32);
            w.u64(*after);
        }
        Ask::Flags { state, after } => {
            w.opt(*state, |w, s| w.u8(s as u8));
            w.u64(*after);
        }
        Ask::Flag(f) => {
            match &f.about {
                About::App(id) => {
                    w.u8(0);
                    w.u32(*id);
                }
                About::Startup(id) => {
                    w.u8(1);
                    w.text(id)?;
                }
                About::Service(id) => {
                    w.u8(2);
                    w.text(id)?;
                }
                About::Driver(id) => {
                    w.u8(3);
                    w.text(id)?;
                }
                About::Event(id) => {
                    w.u8(4);
                    w.0.extend(id.to_le_bytes());
                }
            }
            w.u8(f.level as u8);
            w.text(&f.reason)?;
            w.u8(u8::try_from(f.evidence.len()).ok()?);
            for line in &f.evidence {
                w.text(line)?;
            }
            w.u8(f.suggest as u8);
        }
    }
    decode(&w.0).is_some().then_some(w.0)
}

/// The key and the question, or `None` for anything that is not exactly one request.
pub fn decode(bytes: &[u8]) -> Option<([u8; 16], Ask)> {
    if bytes.len() > MAX_REQUEST {
        return None;
    }
    let mut r = Read(bytes);
    if r.u8()? != VERSION {
        return None;
    }
    let key = r.array::<16>()?;
    let ask = match r.u8()? {
        0 => Ask::Overview,
        1 => Ask::Apps {
            search: r.text(MAX_SEARCH)?,
            running: r.bool()?,
            unsigned: r.bool()?,
            new_days: u16::from_le_bytes(r.array()?),
            after: r.u64()?,
            limit: r.u8().filter(|n| (1..=MAX_ROWS).contains(n))?,
        },
        2 => Ask::App {
            id: r.u32()?,
            days: r.u8().filter(|d| matches!(d, 1 | 7 | 30))?,
        },
        3 => Ask::Startup { after: r.u64()? },
        4 => Ask::Services {
            drivers: r.bool()?,
            running: r.bool()?,
            search: r.text(MAX_SEARCH)?,
            after: r.u64()?,
        },
        5 => Ask::Events {
            group: r.opt(|r| r.one_of(&GROUPS))?,
            app: r.opt(Read::u32)?,
            from: r.i64()?,
            to: r.i64()?,
            after: r.u64()?,
        },
        6 => Ask::Connections {
            app: r.opt(Read::u32)?,
            after: r.u64()?,
        },
        7 => Ask::Flags {
            state: r.opt(|r| r.one_of(&FlagState::ALL))?,
            after: r.u64()?,
        },
        8 => {
            let about = match r.u8()? {
                0 => About::App(r.u32()?),
                1 => About::Startup(r.id()?),
                2 => About::Service(r.id()?),
                3 => About::Driver(r.id()?),
                4 => About::Event(r.i64()?),
                _ => return None,
            };
            let level = r.one_of(&Level::ALL)?;
            let reason = r.text(MAX_REASON)?;
            let lines = usize::from(r.u8()?);
            if lines > MAX_LINES {
                return None;
            }
            let evidence = (0..lines)
                .map(|_| r.text(MAX_LINE))
                .collect::<Option<_>>()?;
            Ask::Flag(NewFlag {
                about,
                level,
                reason,
                evidence,
                suggest: r.one_of(&Suggest::ALL)?,
            })
        }
        _ => return None,
    };
    r.0.is_empty().then_some((key, ask))
}

/// An answer that is too long becomes `Failed` without text.
pub fn encode_answer(status: Status, json: &str) -> Vec<u8> {
    let (status, json) = if json.len() > MAX_ANSWER - 2 {
        (Status::Failed, "")
    } else {
        (status, json)
    };
    let mut out = vec![VERSION, status as u8];
    out.extend(json.as_bytes());
    out
}

pub fn decode_answer(bytes: &[u8]) -> Option<(Status, &str)> {
    if bytes.len() > MAX_ANSWER {
        return None;
    }
    let mut r = Read(bytes);
    if r.u8()? != VERSION {
        return None;
    }
    let status = r.one_of(&Status::ALL)?;
    Some((status, std::str::from_utf8(r.0).ok()?))
}

struct Write(Vec<u8>);

impl Write {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }

    fn text(&mut self, s: &str) -> Option<()> {
        self.0.extend(u16::try_from(s.len()).ok()?.to_le_bytes());
        self.0.extend(s.as_bytes());
        Some(())
    }

    fn opt<T>(&mut self, v: Option<T>, put: impl FnOnce(&mut Write, T)) {
        self.u8(u8::from(v.is_some()));
        if let Some(v) = v {
            put(self, v);
        }
    }
}

/// What is left to read.
struct Read<'a>(&'a [u8]);

impl Read<'_> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.array().map(u8::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.array().map(i64::from_le_bytes)
    }

    fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn one_of<T: Copy>(&mut self, all: &[T]) -> Option<T> {
        all.get(usize::from(self.u8()?)).copied()
    }

    fn opt<T>(&mut self, get: impl FnOnce(&mut Self) -> Option<T>) -> Option<Option<T>> {
        Some(if self.bool()? { Some(get(self)?) } else { None })
    }

    fn text(&mut self, max: usize) -> Option<String> {
        let len = usize::from(u16::from_le_bytes(self.array()?));
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        let s = std::str::from_utf8(head).ok()?;
        (s.chars().count() <= max).then(|| s.to_string())
    }

    fn id(&mut self) -> Option<String> {
        let s = self.text(ID_DIGITS)?;
        (s.len() == ID_DIGITS && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = [7; 16];

    fn every_ask() -> Vec<Ask> {
        let flag = |about| {
            Ask::Flag(NewFlag {
                about,
                level: Level::Dangerous,
                reason: "Unsigned, starts with Windows".into(),
                evidence: vec!["first seen today".into(), "ü".into()],
                suggest: Suggest::Block,
            })
        };
        let id = || "0123456789ab".to_string();
        let mut all = vec![
            Ask::Overview,
            Ask::Apps {
                search: "chrome".into(),
                running: true,
                unsigned: false,
                new_days: 7,
                after: 9,
                limit: 100,
            },
            Ask::App { id: 42, days: 30 },
            Ask::Startup { after: u64::MAX },
            Ask::Services {
                drivers: true,
                running: false,
                search: String::new(),
                after: 0,
            },
            Ask::Events {
                group: Some(Group::Hardware),
                app: Some(3),
                from: -1,
                to: i64::MAX,
                after: 5,
            },
            Ask::Events {
                group: None,
                app: None,
                from: 0,
                to: 0,
                after: 0,
            },
            Ask::Connections {
                app: Some(1),
                after: 2,
            },
            Ask::Flags {
                state: Some(FlagState::Acted),
                after: 1,
            },
            flag(About::App(1)),
            flag(About::Startup(id())),
            flag(About::Service(id())),
            flag(About::Driver(id())),
            flag(About::Event(-4)),
        ];
        all.extend(GROUPS.map(|g| Ask::Events {
            group: Some(g),
            app: None,
            from: 0,
            to: 0,
            after: 0,
        }));
        all
    }

    #[test]
    fn every_variant_comes_back() {
        for ask in every_ask() {
            let bytes = encode(&KEY, &ask).unwrap();
            assert_eq!(decode(&bytes), Some((KEY, ask)));
        }
        for status in Status::ALL {
            let bytes = encode_answer(status, "{}");
            assert_eq!(decode_answer(&bytes), Some((status, "{}")));
        }
    }

    #[test]
    fn limits_hold() {
        let flag = |reason: usize, lines: usize, line: usize| {
            Ask::Flag(NewFlag {
                about: About::App(1),
                level: Level::Look,
                reason: "\u{10000}".repeat(reason),
                evidence: vec!["\u{10000}".repeat(line); lines],
                suggest: Suggest::Nothing,
            })
        };
        let longest = encode(&KEY, &flag(MAX_REASON, MAX_LINES, MAX_LINE)).unwrap();
        assert!(longest.len() <= MAX_REQUEST);
        for bad in [
            flag(MAX_REASON + 1, 0, 0),
            flag(0, MAX_LINES + 1, 0),
            flag(0, 1, MAX_LINE + 1),
            flag(70_000, 0, 0),
            Ask::App { id: 1, days: 2 },
            Ask::Apps {
                search: String::new(),
                running: false,
                unsigned: false,
                new_days: 0,
                after: 0,
                limit: 101,
            },
        ] {
            assert_eq!(encode(&KEY, &bad), None);
        }
        let long = "x".repeat(MAX_ANSWER);
        let cut = encode_answer(Status::Ok, &long);
        assert_eq!(decode_answer(&cut), Some((Status::Failed, "")));
    }

    #[test]
    fn broken_messages_never_panic() {
        let all: Vec<_> = every_ask()
            .iter()
            .map(|a| encode(&KEY, a).unwrap())
            .collect();
        for bytes in &all {
            for len in 0..bytes.len() {
                assert_eq!(decode(&bytes[..len]), None);
            }
            assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        }
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..100_000 {
            let mut bytes = all[next(all.len())].clone();
            for _ in 0..=next(4) {
                let at = next(bytes.len());
                bytes[at] = next(256) as u8;
            }
            match next(8) {
                0 => bytes.truncate(next(bytes.len())),
                1 => bytes.extend((0..next(20)).map(|_| next(256) as u8)),
                _ => {}
            }
            if let Some((key, ask)) = decode(&bytes) {
                assert_eq!(decode(&encode(&key, &ask).unwrap()), Some((key, ask)));
            }
            let _ = decode_answer(&bytes);
        }
    }
}
