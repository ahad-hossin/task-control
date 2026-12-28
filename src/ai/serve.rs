//! The thread that answers the AI: format, key, state, rate, caller, answer, log. T7.
//!
//! It gets a `View` and never `Shared`, so there is nothing here with which one could act. A test
//! holds the list of all that this and what it uses may name.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::ai::pipe::{Caller, Conn, Server, Stop};
use crate::ai::view::View;
use crate::ai::wire::{decode, encode_answer, Ask, Status};
use crate::ai::{About, ClientState};

/// Questions that one client may ask in a minute.
pub const PER_MINUTE: u32 = 60;
const MINUTE: Duration = Duration::from_secs(60);
/// After a question that got no answer, so that somebody who goes on asking costs next to nothing.
const PAUSE: Duration = Duration::from_millis(100);

/// What the clients have used of their rates: since when, and how many questions.
#[derive(Default)]
pub struct Limits(HashMap<i64, (Instant, u32)>);

impl Limits {
    /// Which question of its minute this is, from 1.
    fn count(&mut self, client: i64, now: Instant) -> u32 {
        self.0
            .retain(|_, (since, _)| now.saturating_duration_since(*since) < MINUTE);
        let (_, n) = self.0.entry(client).or_insert((now, 0));
        *n = n.saturating_add(1);
        *n
    }
}

/// What is to be written down about a question.
pub struct Entry {
    client: i64,
    ask: u8,
    about: String,
}

/// Answers until `stop` is set.
pub fn run(view: &View, server: &mut Server, stop: &Stop) {
    let mut limits = Limits::default();
    while let Some(conn) = server.next(stop.handle()) {
        if one(view, &mut limits, conn) != Status::Ok && stop.wait(PAUSE) {
            return;
        }
    }
}

fn one(view: &View, limits: &mut Limits, conn: Conn) -> Status {
    let Some(bytes) = conn.read() else {
        return Status::Bad;
    };
    let (status, json, entry) = reply(view, limits, &bytes, Instant::now(), || conn.caller());
    conn.write(&encode_answer(status, &json));
    if let Some(e) = entry {
        view.log(e.client, e.ask, e.about, json.len(), status);
    }
    status
}

/// The answer to one request, and what goes into the log. `caller` reads the whole program that
/// asks, so it is called only for a client whom the user has not refused, and within its rate.
pub fn reply(
    view: &View,
    limits: &mut Limits,
    bytes: &[u8],
    now: Instant,
    caller: impl FnOnce() -> Option<Caller>,
) -> (Status, String, Option<Entry>) {
    let none = |status| (status, String::new(), None);
    let Some((key, ask)) = decode(bytes) else {
        return none(Status::Bad);
    };
    let client = match view.client(&key) {
        Some(Some(client)) => client,
        // No prompt, no log and no reason: whoever has no key must not get at the user.
        Some(None) => return none(Status::NoKey),
        None => return none(Status::Failed),
    };
    let n = limits.count(client.id, now);
    // The first question over the limit is in the log, and not the thousands that may follow.
    let entry = (n <= PER_MINUTE + 1).then(|| Entry {
        client: client.id,
        ask: ask.tag(),
        about: about(&ask),
    });
    let (status, json) = if client.state == ClientState::Refused || !view.on() {
        (Status::Refused, String::new())
    } else if n > PER_MINUTE {
        (Status::Busy, String::new())
    } else {
        match caller().and_then(|caller| view.came(&client, caller)) {
            Some(ClientState::Allowed) => {
                // The user's language is no business of the AI, which reads what the history has.
                let answer = crate::lang::english(|| answer(view, client.id, ask));
                // The user may have changed their mind in the meantime.
                match view.client(&key) {
                    _ if !view.on() => (Status::Refused, String::new()),
                    Some(Some(c)) if c.state == ClientState::Allowed => answer,
                    Some(Some(c)) if c.state != ClientState::Refused => {
                        (Status::Wait, String::new())
                    }
                    Some(_) => (Status::Refused, String::new()),
                    None => (Status::Failed, String::new()),
                }
            }
            Some(ClientState::New | ClientState::Asked) => (Status::Wait, String::new()),
            Some(ClientState::Refused) => (Status::Refused, String::new()),
            None => (Status::Failed, String::new()),
        }
    };
    (status, json, entry)
}

/// Every question there is, and nothing else: a new one does not compile before it is here.
fn answer(view: &View, client: i64, ask: Ask) -> (Status, String) {
    let json = match ask {
        Ask::Overview => view.overview(),
        Ask::Apps {
            search,
            running,
            unsigned,
            new_days,
            after,
            limit,
        } => view.apps(&search, running, unsigned, new_days, after, limit),
        Ask::App { id, days } => view.app(id, days),
        Ask::Startup { after } => view.startup(after),
        Ask::Services {
            drivers,
            running,
            search,
            after,
        } => view.services(drivers, running, &search, after),
        Ask::Events {
            group,
            app,
            from,
            to,
            after,
        } => view.events(group, app, from, to, after),
        Ask::Connections { app, after } => view.connections(app, after),
        Ask::Flags { state, after } => view.flags(client, state, after),
        Ask::Flag(flag) => return view.flag(client, &flag),
    };
    (Status::Ok, json)
}

/// What a question was about, for the user to read in the log.
fn about(ask: &Ask) -> String {
    let app = |id: &Option<u32>| id.map_or(String::new(), |id| format!("app-{id}"));
    match ask {
        Ask::Overview | Ask::Startup { .. } | Ask::Flags { .. } => String::new(),
        Ask::Apps { search, .. } | Ask::Services { search, .. } => search.clone(),
        Ask::App { id, .. } => app(&Some(*id)),
        Ask::Events { app: id, .. } | Ask::Connections { app: id, .. } => app(id),
        Ask::Flag(flag) => match &flag.about {
            About::App(id) => app(&Some(*id)),
            About::Startup(id) => format!("startup-{id}"),
            About::Service(id) => format!("service-{id}"),
            About::Driver(id) => format!("driver-{id}"),
            About::Event(id) => format!("event-{id}"),
        },
    }
}
