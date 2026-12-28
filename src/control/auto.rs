//! Automatic rules and efficiency mode: what is watched, over which limit, for how long, what is then
//! done, and how it is undone.
//!
//! Whatever changes a process here first stores what the process had before, one row of the table
//! `held`, and waits for that. The row goes only after the process has its own values back. So what
//! a crash leaves behind is undone at the next start, on exactly those processes.
//!
//! Known limit: Windows starts a program with the low priority of the one that starts it. For a
//! process of the same app that is seen and undone, for one of another app it stays, and the
//! details of the app say so.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use rusqlite::Connection;

use super::*;
use crate::events::{self, Event, Who};
use crate::lang;
use crate::model::{A_CPU, A_DISK_R, A_DISK_W, A_MEM};
use crate::ui::fmt as units;

/// What is measured. The unit of the limit: 0.01% of the PC, MB, KB/s, KB/s.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Of {
    Cpu = 1,
    Memory = 2,
    Disk = 3,
    Network = 4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Then {
    Tell = 1,
    Lower = 2,
    Efficiency = 3,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Auto {
    pub of: Of,
    pub limit: u32,
    pub minutes: u16,
    pub then: Then,
}

/// The bits of `minutes`.
const MINUTES: u64 = 0xFFF;

impl Auto {
    /// `Rule::value`: bits 0..4 what, 4..8 action, 8..20 minutes (at most 4095), 20..52 limit.
    pub fn pack(self) -> i64 {
        let minutes = u64::from(self.minutes).min(MINUTES);
        let v =
            self.of as u64 | (self.then as u64) << 4 | minutes << 8 | u64::from(self.limit) << 20;
        v as i64
    }

    /// `None` for anything that `pack` does not make, and for a limit or a time of zero.
    pub fn unpack(v: i64) -> Option<Auto> {
        let v = u64::try_from(v).ok().filter(|v| v >> 52 == 0)?;
        let of = [Of::Cpu, Of::Memory, Of::Disk, Of::Network];
        let then = [Then::Tell, Then::Lower, Then::Efficiency];
        let auto = Auto {
            of: of.into_iter().find(|o| *o as u64 == v & 0xF)?,
            then: then.into_iter().find(|t| *t as u64 == v >> 4 & 0xF)?,
            minutes: (v >> 8 & MINUTES) as u16,
            limit: (v >> 20) as u32,
        };
        (auto.minutes > 0 && auto.limit > 0).then_some(auto)
    }

    /// 1 when the limit is in the unit of the values of an app, 1024 when it is in 1024 of them.
    fn scale(self) -> u64 {
        if self.of == Of::Cpu {
            1
        } else {
            1024
        }
    }

    /// "over 25%", "over 4 GB".
    pub fn over(self) -> String {
        tf!("over {limit}", limit = self.of.amount(self.limit.into()))
    }

    /// "for 10 minutes".
    pub fn time(self) -> String {
        match self.minutes {
            n if n >= 60 && n % 60 == 0 => tn!(n = n / 60, "for {n} hour", "for {n} hours"),
            n => tn!(n, "for {n} minute", "for {n} minutes"),
        }
    }

    /// The same for a whole sentence: "10 minutes".
    fn span(self) -> String {
        match self.minutes {
            n if n >= 60 && n % 60 == 0 => tn!(n = n / 60, "{n} hour", "{n} hours"),
            n => tn!(n, "{n} minute", "{n} minutes"),
        }
    }

    /// The whole rule in words.
    pub fn text(self) -> String {
        let limit = self.of.amount(self.limit.into());
        let (of, time) = (self.of.name(), self.span());
        match self.then {
            Then::Tell => tf!(
                "When {of} is over {limit} for {time}, tell me",
                of = of,
                limit = limit,
                time = time
            ),
            Then::Lower => tf!(
                "When {of} is over {limit} for {time}, lower its priority",
                of = of,
                limit = limit,
                time = time
            ),
            Then::Efficiency => tf!(
                "When {of} is over {limit} for {time}, use efficiency mode",
                of = of,
                limit = limit,
                time = time
            ),
        }
    }
}

impl Then {
    pub fn name(self) -> &'static str {
        match self {
            Then::Tell => t!("tell me"),
            Then::Lower => t!("lower its priority"),
            Then::Efficiency => t!("use efficiency mode"),
        }
    }
}

impl Of {
    /// In the middle of a sentence.
    pub fn name(self) -> &'static str {
        match self {
            Of::Cpu => "CPU",
            Of::Memory => t!("memory"),
            Of::Disk => t!("disk use"),
            Of::Network => t!("network use"),
        }
    }

    /// `v` in the unit of the limit.
    pub fn amount(self, v: u64) -> String {
        let text = match self {
            Of::Cpu => units::pct(v),
            Of::Memory => units::bytes(v << 20),
            Of::Disk | Of::Network => units::rate(v << 10),
        };
        text.replace(if lang::decimal_comma() { ",0" } else { ".0" }, "")
    }

    fn value(self, e: &Entry) -> u64 {
        match self {
            Of::Cpu => e.v[A_CPU],
            Of::Memory => e.v[A_MEM],
            Of::Disk => e.v[A_DISK_R] + e.v[A_DISK_W],
            Of::Network => e.v[A_NET_RX] + e.v[A_NET_TX],
        }
    }
}

/// Since when the app is over the limit of its automatic rule, and what was measured then.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Acting {
    pub since: i64,
    pub value: u64,
}

/// What the rules of an app want for its processes now. The only source of that.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Want {
    /// Their own values, but for the class of the priority rule, if there is one.
    Own(Option<Prio>),
    /// At most below normal.
    Lower,
    Efficiency,
}

/// What a process had before one of these rules has changed it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Held {
    pub app: u32,
    pub prio: Prio,
    /// As in `Target::throttle`.
    pub slow: Option<bool>,
}

impl State {
    pub(crate) fn want(&self) -> Want {
        let then = self.auto.filter(|_| self.acting.is_some()).map(|a| a.then);
        match then {
            _ if self.efficiency => Want::Efficiency,
            Some(Then::Efficiency) => Want::Efficiency,
            Some(Then::Lower) => Want::Lower,
            _ => Want::Own(self.prio),
        }
    }
}

impl Want {
    /// It is more than a priority rule, so what the processes had is kept in `held`.
    pub(crate) fn changes(self) -> bool {
        !matches!(self, Want::Own(_))
    }

    /// Whether a process with this base priority has it.
    pub(super) fn fits(self, base: i32) -> bool {
        match self {
            Want::Own(prio) => prio.is_none_or(|p| p.base() == base),
            Want::Lower => base <= Prio::BelowNormal.base(),
            Want::Efficiency => base == Prio::Low.base(),
        }
    }

    /// What a process gets that had `had`.
    fn gives(self, had: &Held) -> (Prio, Option<bool>) {
        match self {
            Want::Own(prio) => (prio.unwrap_or(had.prio), had.slow),
            Want::Lower => (had.prio.min(Prio::BelowNormal), had.slow),
            Want::Efficiency => (Prio::Low, Some(true)),
        }
    }
}

/// The rows of `held`, each with the path of its app. Those that cannot be right are deleted.
pub(super) fn held(c: &Connection) -> rusqlite::Result<Vec<(ProcKey, String, Held)>> {
    c.execute(
        "DELETE FROM held WHERE app NOT IN (SELECT id FROM app)
         OR prio NOT IN (0,1,2,3,4) OR slow NOT IN (0,1,2)",
        [],
    )?;
    let sql = "SELECT pid,start,app,prio,slow,path FROM held JOIN app ON id=app";
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        let (pid, start) = (r.get(0)?, r.get(1)?);
        let had = Held {
            app: r.get(2)?,
            prio: Prio::from_stored(r.get(3)?).unwrap_or(Prio::Normal),
            slow: match r.get(4)? {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            },
        };
        Ok((ProcKey { pid, start }, r.get(5)?, had))
    })?;
    Ok(rows.flatten().collect())
}

fn give(t: &Target, (prio, slow): (Prio, Option<bool>)) -> Result<(), No> {
    let mut res = Ok(());
    if t.class() != Some(prio) {
        res = t.set_class(prio);
    }
    if t.throttle() != slow {
        res = res.and(t.set_throttle(slow));
    }
    res
}

/// For the history.
fn processes(n: u32) -> String {
    let many = if n == 1 { "" } else { "es" };
    format!("{n} process{many}") // lang: no
}

impl Worker {
    pub(super) fn state(&self, app: u32) -> State {
        let mut state = State::default();
        let mine = self.rules.iter().filter(|r| r.0 == app);
        mine.for_each(|r| state.add(&r.1));
        state.acting = self.acting.get(&app).map(|a| a.0);
        state
    }

    fn held_of(&self, app: u32) -> Vec<ProcKey> {
        let mine = self.held.iter().filter(|h| h.1.app == app);
        mine.map(|h| *h.0).collect()
    }

    /// The priority rule that gave them `was` is gone, so afterwards they get `prio`.
    pub(super) fn own_again(&mut self, app: u32, was: i64, prio: Prio) {
        let mine = self.held.iter_mut().filter(|h| h.1.app == app);
        let mut rows = Vec::new();
        for (key, had) in mine.filter(|h| h.1.prio as i64 == was) {
            had.prio = prio;
            rows.push((*key, *had));
        }
        if let (false, Some(meta)) = (rows.is_empty(), self.meta(app)) {
            self.store(app, &meta.path, &rows);
        }
    }

    /// Stores what these processes have, before they are changed. False if that is not certain.
    fn store(&self, app: u32, path: &str, rows: &[(ProcKey, Held)]) -> bool {
        let (path, all) = (path.to_string(), rows.to_vec());
        let save = move |db: &mut Db| {
            db.insert_app(app, &path, unix_now())?;
            let tx = db.conn().transaction()?;
            for (k, h) in all {
                let slow = h.slow.map_or(0, |on| if on { 1 } else { 2 });
                tx.execute(
                    "INSERT OR REPLACE INTO held(pid,start,app,prio,slow) VALUES(?1,?2,?3,?4,?5)",
                    (k.pid, k.start, app, h.prio as i64, slow),
                )?;
            }
            tx.commit()
        };
        self.db(save).is_some()
    }

    fn unstore(&self, keys: Vec<ProcKey>) {
        self.shared.write_db(Box::new(move |db| {
            let tx = db.conn().transaction()?;
            for k in keys {
                tx.execute(
                    "DELETE FROM held WHERE pid=?1 AND start=?2",
                    (k.pid, k.start),
                )?;
            }
            tx.commit()?;
            Ok(Reply::Done)
        }));
    }

    /// Gives these processes of the app what its rules want now, or what they had before. False if
    /// what they have could not be stored: then the automatic rule changes nothing.
    pub(super) fn settle(&mut self, app: u32, keys: &[ProcKey], r: &mut Report) -> bool {
        let want = self.state(app).want();
        let Some(meta) = self.meta(app) else {
            return true;
        };
        if !want.changes() {
            self.give_back(&meta, want, keys, r);
            return true;
        }
        // The class that a process gets from the one that starts it.
        let top = Held {
            app,
            prio: Prio::High,
            slow: None,
        };
        let passed_on = want.gives(&top).0;
        let usual = self.held_of(app);
        let usual = usual.iter().any(|k| self.held[k].prio >= Prio::Normal);
        let (mut new, mut targets) = (Vec::new(), Vec::new());
        for t in open_all(&meta, keys, true, PROCESS_SET_INFORMATION, r) {
            if !self.held.contains_key(&t.key()) {
                let (class, slow) = (t.class(), t.throttle());
                let Some(prio) = class else {
                    let why = t!("It has the priority Realtime and is left alone");
                    r.failed.push((t.pid(), why.into()));
                    continue;
                };
                let mut had = Held { app, prio, slow };
                if usual && prio == passed_on && slow.is_none() {
                    had.prio = Prio::Normal;
                } else if want.gives(&had) == (prio, slow) {
                    continue; // it has that by itself, so there is nothing to undo
                }
                new.push((t.key(), had));
            }
            targets.push(t);
        }
        // What the user has turned on by hand is done all the same.
        let must = self.rule(app, RuleKind::Efficiency).is_none();
        let saved = new.is_empty() || self.store(app, &meta.path, &new);
        if !saved && must {
            // It may still be written after we have given up.
            self.unstore(new.iter().map(|r| r.0).collect());
            return false;
        }
        self.held.extend(new);
        for t in &targets {
            match give(t, want.gives(&self.held[&t.key()])) {
                Ok(()) => r.done += 1,
                Err(No::Gone) => {}
                Err(e) => r.failed.push((t.pid(), e.to_string())),
            }
        }
        if !saved {
            unsaved(&mut r.note);
        }
        true
    }

    /// What does not work now stays in `held`: `tidy` tries it again, and so does the next start.
    fn give_back(&mut self, meta: &AppMeta, want: Want, keys: &[ProcKey], r: &mut Report) {
        let mut done = Vec::new();
        for &key in keys {
            let Some(had) = self.held.get(&key) else {
                continue;
            };
            let t = Target::open(key, meta, true, PROCESS_SET_INFORMATION);
            match t.and_then(|t| give(&t, want.gives(had))) {
                Ok(()) => r.done += 1,
                Err(No::Gone) => {}
                Err(e) => {
                    r.failed.push((key.pid, e.to_string()));
                    continue;
                }
            }
            self.held.remove(&key);
            done.push(key);
        }
        if !done.is_empty() {
            self.unstore(done);
        }
    }

    /// Undoes what is left over, and forgets the processes that have ended.
    pub(super) fn tidy(&mut self) {
        self.tidied = Instant::now();
        let mut apps: Vec<u32> = self.held.values().map(|h| h.app).collect();
        apps.sort_unstable();
        apps.dedup();
        for app in apps {
            let mut keys = self.held_of(app);
            if !self.state(app).want().changes() {
                self.settle(app, &keys, &mut Report::default());
                continue;
            }
            let Some(meta) = self.meta(app) else {
                continue;
            };
            let right = PROCESS_QUERY_LIMITED_INFORMATION;
            keys.retain(|&k| {
                !self.mine(app, k) && matches!(Target::open(k, &meta, true, right), Err(No::Gone))
            });
            if !keys.is_empty() {
                keys.iter().for_each(|k| _ = self.held.remove(k));
                self.unstore(keys);
            }
        }
    }

    /// Efficiency mode of an app, on and off.
    pub(super) fn efficiency(&mut self, app: u32, on: bool) -> Report {
        if !on {
            return self.drop_rule(app, RuleKind::Efficiency);
        }
        let mut r = Report {
            app,
            ..Report::default()
        };
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let keys = self.running(app);
        if let Some(guard) = guard_of(&meta, true).or_else(|| live_guard(&meta, &keys)) {
            return Report::failed(app, guard);
        }
        let old = self.rule(app, RuleKind::Efficiency).is_some();
        let saved = old || self.add(app, new_rule(RuleKind::Efficiency, &meta.path));
        self.settle(app, &keys, &mut r);
        if !old && r.done == 0 && !r.failed.is_empty() {
            // Windows took it for none of them: then it is not the state either.
            self.drop_rule(app, RuleKind::Efficiency);
            return r;
        }
        if !saved && r.note.is_none() {
            unsaved(&mut r.note);
        }
        r
    }

    /// Makes or changes the automatic rule of an app, or takes it away.
    pub(super) fn auto(&mut self, app: u32, want: Option<Auto>) -> Report {
        let Some(want) = want else {
            return self.drop_rule(app, RuleKind::Auto);
        };
        let Some(meta) = self.meta(app) else {
            return Report::failed(app, No::Gone);
        };
        let guard = guard_of(&meta, true).or_else(|| live_guard(&meta, &self.running(app)));
        if let Some(guard) = guard {
            return Report::failed(app, guard);
        }
        let mut r = Report {
            app,
            ..Report::default()
        };
        if self.state(app).auto == Some(want) {
            return r;
        }
        self.rest(app, "You changed the rule"); // lang: no
        let value = want.pack();
        let saved = match self.rule(app, RuleKind::Auto).map(|r| r.id) {
            Some(id) => {
                let mine = self.rules.iter_mut().filter(|(_, r)| r.id == id);
                mine.for_each(|(_, r)| r.value = value);
                let sql = "UPDATE rule SET value=?2 WHERE id=?1";
                self.db(move |db| db.conn().execute(sql, (id, value)))
                    .is_some()
            }
            None => {
                let mut rule = new_rule(RuleKind::Auto, &meta.path);
                rule.value = value;
                self.add(app, rule)
            }
        };
        if !saved {
            unsaved(&mut r.note);
        }
        r
    }

    /// Takes away a rule of these two kinds and undoes it, also for the folders that the app had
    /// before an update: from there it would come back.
    fn drop_rule(&mut self, app: u32, kind: RuleKind) -> Report {
        let mut r = Report {
            app,
            ..Report::default()
        };
        let Some(rule) = self.rule(app, kind).cloned() else {
            r.note = Some(t!("There was nothing to turn off").into());
            return r;
        };
        let mut all = self.would_bring_back(app, &rule);
        all.push((app, rule.id));
        self.rules.retain(|(_, r)| !all.iter().any(|a| a.1 == r.id));
        let saved = self.forget(all.iter().map(|a| a.1).collect());
        for (app, _) in all {
            if kind == RuleKind::Auto {
                self.rest(app, "You removed the rule"); // lang: no
            }
            let keys = self.held_of(app);
            self.settle(app, &keys, &mut r);
        }
        if !saved {
            unsaved(&mut r.note);
        }
        r
    }

    /// The app is over the limit of its rule, or under it again.
    pub(super) fn auto_act(&mut self, app: u32, on: bool, value: u64) {
        if !on {
            return self.rest(app, "It was back under the limit"); // lang: no
        }
        let idle = !self.shared.paused.load(Relaxed) && !self.acting.contains_key(&app);
        let (Some(auto), Some(meta), true) = (self.state(app).auto, self.meta(app), idle) else {
            return;
        };
        let since = unix_now();
        let act = (Acting { since, value }, String::new());
        self.acting.insert(app, act);
        // What `did` says is for the history, so it is English, with the reasons in it.
        let did = if auto.then == Then::Tell {
            let text = tf!(
                "Its {of} is over {limit} for {time}. It is {now} now.",
                of = auto.of.name(),
                limit = auto.of.amount(auto.limit.into()),
                time = auto.span(),
                now = auto.of.amount(value)
            ); // lang: max 255
            let title = tf!("{app} is over your limit", app = meta.name); // lang: max 63
            self.say(title, text, false);
            "Told you".to_string() // lang: no
        } else {
            let mut r = Report::default();
            let guard = guard_of(&meta, true);
            let keys = if guard.is_none() {
                self.running(app)
            } else {
                Vec::new()
            };
            if !lang::english(|| self.settle(app, &keys, &mut r)) {
                self.acting.remove(&app);
                if !std::mem::replace(&mut self.said, true) {
                    let text = t!(
                        "Task Control cannot write to its history now. Without that it could not \
                         undo the change later, so nothing was changed."
                    ); // lang: max 255
                    let title = tf!("The rule for {app} did not act", app = meta.name); // lang: max 63
                    self.say(title, text.into(), true);
                }
                return;
            }
            self.said = false;
            let why = r.failed.first().map(|f| f.1.clone());
            let guard = guard.map(|g| lang::english(|| g.to_string()));
            // lang: no
            match (guard.or(why), r.done) {
                (Some(why), 0) => format!("Nothing. {why}"),
                (None, 0) => "Nothing, it had a low priority already".into(),
                (_, n) if auto.then == Then::Lower => {
                    format!("Lowered the priority of {}", processes(n))
                }
                (_, n) => format!("Turned on efficiency mode for {}", processes(n)),
            }
        };

        let (rule, now) = lang::english(|| (auto.text(), auto.of.amount(value)));
        let detail = format!("Rule: {rule}\nMeasured: {now}\nDid: {did}"); // lang: no
        self.tell(app, &meta, since, 1, detail.clone());
        if let Some(act) = self.acting.get_mut(&app) {
            act.1 = detail;
        }
    }

    /// The rule stops acting, and everything it has changed is undone. `why` is for the history.
    pub(super) fn rest(&mut self, app: u32, why: &str) {
        let Some((acting, detail)) = self.acting.remove(&app) else {
            return;
        };
        let (keys, mut r) = (self.held_of(app), Report::default());
        // Efficiency mode or a priority that the user has set stays.
        self.settle(app, &keys, &mut r);
        let Some(meta) = self.meta(app) else {
            return;
        };
        // lang: no
        let mut detail = format!("{detail}\nEnded: {why}");
        if self.state(app).want().changes() {
            detail += "\nUndone: Not yet, efficiency mode is on for this app";
        } else if r.done > 0 {
            detail += &format!("\nUndone: {} as before", processes(r.done));
        }
        self.tell(app, &meta, acting.since, 0, detail);
    }

    pub(super) fn rest_all(&mut self, why: &str) {
        let apps: Vec<u32> = self.acting.keys().copied().collect();
        apps.into_iter().for_each(|app| self.rest(app, why));
    }

    fn say(&self, title: String, text: String, warning: bool) {
        self.shared.notify(Notice::Say {
            title,
            text,
            warning,
        });
    }

    /// `n` as in `Event`: 1 when it begins, 0 when it ends.
    fn tell(&self, app: u32, meta: &AppMeta, since: i64, n: u32, detail: String) {
        let ev = Event {
            t: since,
            until: unix_now(),
            kind: events::Kind::RuleActed,
            who: Who::App(app),
            key: meta.path.clone(),
            subject: meta.name.clone(),
            detail,
            n,
        };
        events::record(&self.shared, ev);
    }
}

/// Milliseconds. A longer time between two values: nobody knows what happened, as after sleep.
const BREAK: i64 = 5_000;
/// The values that are averaged, one a second.
const MEAN: usize = 10;
const MINUTE: i64 = 60_000;
/// A rule that acts again within this time holds on for twice as long, but not for longer than this.
const HOUR: i64 = 60 * MINUTE;
/// How long the control thread may take until `State::acting` tells the same as a meter.
const SLACK: i64 = 10_000;

/// The clock of one automatic rule. Times are milliseconds that only go forward.
struct Meter {
    rule: Auto,
    values: VecDeque<u64>,
    /// The value of the last second: whether the network was known then is only told afterwards.
    late: Option<u64>,
    last: Option<i64>,
    /// The mean is over the limit, and for how long it has been on this side.
    over: bool,
    run: i64,
    acting: bool,
    /// When that last changed.
    turned: Option<i64>,
    /// How long it has to be under the limit before the rule ends.
    hold: i64,
}

impl Meter {
    fn new(rule: Auto) -> Meter {
        Meter {
            rule,
            values: VecDeque::new(),
            late: None,
            last: None,
            over: false,
            run: 0,
            acting: false,
            turned: None,
            hold: 0,
        }
    }

    /// `None`: not known, so the clock stands still. Says when the rule begins or ends, with what
    /// was measured.
    fn push(&mut self, t: i64, value: Option<u64>) -> Option<(bool, u64)> {
        let step = self.last.map_or(0, |l| t - l);
        self.last = Some(t);
        if !(0..=BREAK).contains(&step) {
            self.values.clear();
            (self.over, self.run) = (self.acting, 0);
            return None;
        }
        self.values.push_back(value?);
        if self.values.len() > MEAN {
            self.values.pop_front();
        } else if self.values.len() < MEAN {
            return None;
        }
        let mean = self.values.iter().sum::<u64>() / MEAN as u64;
        let over = mean > u64::from(self.rule.limit) * self.rule.scale();
        if over == self.over {
            self.run += step;
        } else {
            (self.over, self.run) = (over, 0);
        }
        let least = i64::from(self.rule.minutes) * MINUTE;
        let need = if self.acting { self.hold } else { least };
        if over == self.acting || self.run < need {
            return None;
        }
        if over {
            let again = self.turned.is_some_and(|end| t - end < HOUR);
            self.hold = if again { (self.hold * 2).min(HOUR) } else { 0 }.max(least);
        }
        (self.acting, self.turned) = (over, Some(t));
        Some((over, mean / self.rule.scale()))
    }
}

/// The clocks of all automatic rules, for `Watch`.
#[derive(Default)]
pub(super) struct Meters {
    all: HashMap<u32, Meter>,
    begun: Option<Instant>,
}

impl Meters {
    /// After the rules have changed. A rule that is the same keeps its clock.
    pub(super) fn take(&mut self, rules: &Rules) {
        self.all
            .retain(|app, m| rules.apps.get(app).and_then(|s| s.auto) == Some(m.rule));
        for (app, state) in &rules.apps {
            if let Some(rule) = state.auto {
                self.all.entry(*app).or_insert_with(|| Meter::new(rule));
            }
        }
    }

    /// `cur` as in `Watch::tick`.
    pub(super) fn tick(&mut self, shared: &Shared, cur: &[Entry], send: impl Fn(Job)) {
        if !self.all.is_empty() {
            let begun = *self.begun.get_or_insert_with(Instant::now);
            self.at(begun.elapsed().as_millis() as i64, shared, cur, send);
        }
    }

    fn at(&mut self, t: i64, shared: &Shared, cur: &[Entry], send: impl Fn(Job)) {
        // Of the second before this one: the sampler tells it after this.
        let no_net = lock(&shared.live).unknown.net;
        let rules = lock(&shared.rules);
        for (&app, m) in &mut self.all {
            // An app that is not listed uses nothing.
            let mine = cur.iter().find(|e| e.id == app);
            let now = mine.map_or(0, |e| m.rule.of.value(e));
            let mut value = (!cur.is_empty()).then_some(now);
            if m.rule.of == Of::Network {
                value = std::mem::replace(&mut m.late, value).filter(|_| !no_net);
            }
            // It did not act after all, or was stopped, as when recording was paused.
            let acting = rules.apps.get(&app).is_some_and(|s| s.acting.is_some());
            if acting != m.acting && m.turned.is_none_or(|at| t - at >= SLACK) {
                (m.acting, m.over, m.run, m.turned) = (acting, acting, 0, None);
                m.hold = m.hold.max(i64::from(m.rule.minutes) * MINUTE);
            }
            if let Some((on, value)) = m.push(t, value) {
                send(Job::AutoAct { app, on, value });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: Auto = Auto {
        of: Of::Cpu,
        limit: 2500,
        minutes: 1,
        then: Then::Lower,
    };

    /// Pushes a value for each second from `from` up to `to`, and says at which seconds it turned.
    fn run(m: &mut Meter, secs: std::ops::Range<i64>, v: Option<u64>) -> Vec<(i64, bool)> {
        let one = |s: i64| m.push(s * 1000, v).map(|(on, _)| (s, on));
        secs.filter_map(one).collect()
    }

    #[test]
    fn it_acts_and_ends_at_the_exact_second() {
        let mut m = Meter::new(RULE);
        // The first mean is there after 10 values, and then a minute has to pass.
        assert_eq!(run(&mut m, 0..200, Some(2600)), [(69, true)]);
        // The mean of 9 x 2600 and 1 x 1600 is at the limit, which is not over it.
        assert_eq!(run(&mut m, 200..400, Some(1600)), [(260, false)]);
        // At the limit all the time: never.
        assert_eq!(run(&mut Meter::new(RULE), 0..900, Some(2500)), []);
        // A short rest begins the minute again, once it is out of the mean.
        let mut m = Meter::new(RULE);
        assert_eq!(run(&mut m, 0..60, Some(2600)), []);
        assert_eq!(run(&mut m, 60..62, Some(0)), []);
        assert_eq!(run(&mut m, 62..200, Some(2600)), [(131, true)]);
    }

    #[test]
    fn unknown_is_neither_over_nor_under() {
        let mut m = Meter::new(RULE);
        assert_eq!(run(&mut m, 0..30, Some(2600)), []);
        assert_eq!(run(&mut m, 30..500, None), []);
        // It goes on where it stood: 20 of 60 seconds.
        assert_eq!(run(&mut m, 500..600, Some(2600)), [(539, true)]);
        assert_eq!(run(&mut m, 600..5000, None), []);
        assert_eq!(run(&mut m, 5000..5100, Some(0)), [(5060, false)]);
    }

    #[test]
    fn sleep_and_a_clock_set_back_begin_again() {
        for later in [1000, 10] {
            let mut m = Meter::new(RULE);
            assert_eq!(run(&mut m, 40..100, Some(2600)), []);
            let turned = run(&mut m, later..later + 200, Some(2600));
            // One second more: what came before the first value is not known.
            assert_eq!(turned, [(later + 70, true)]);
            // And while it acts.
            assert_eq!(run(&mut m, 5000..5300, Some(0)), [(5070, false)]);
        }
    }

    #[test]
    fn a_rule_that_swings_holds_on_longer() {
        let mut m = Meter::new(RULE);
        let mut t = 0;
        let mut held = Vec::new();
        for _ in 0..9 {
            t = run(&mut m, t..t + 200, Some(9000))[0].0 + 1;
            let end = run(&mut m, t..t + 4000, Some(0))[0].0;
            held.push((end - t) / 60);
            t = end + 1;
        }
        assert_eq!(held, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        // After an hour of rest it begins again.
        run(&mut m, t..t + 3700, Some(0));
        t = run(&mut m, t + 3700..t + 4000, Some(9000))[0].0 + 1;
        assert_eq!((run(&mut m, t..t + 999, Some(0))[0].0 - t) / 60, 1);
    }

    #[test]
    fn meters_follow_the_rules_and_the_network() {
        let shared = Shared::new(None);
        let mut all = Meters::default();
        let mut rules = Rules::default();
        let net = Auto {
            of: Of::Network,
            limit: 1024,
            ..RULE
        };
        let state = |auto| State {
            auto: Some(auto),
            ..State::default()
        };
        rules.apps.insert(1, state(net));
        rules.apps.insert(2, State::default());
        all.take(&rules);
        assert_eq!(all.all.len(), 1);
        let mut e = Entry {
            id: 1,
            ..Entry::default()
        };
        e.v[A_NET_RX] = 2 << 20;
        let sent = std::cell::RefCell::new(Vec::new());
        let tick = |all: &mut Meters, s: i64, cur: &[Entry]| {
            all.at(s * 1000, &shared, cur, |j| sent.borrow_mut().push((s, j)));
        };
        // The bytes of these seconds were lost, which is told a tick later.
        lock(&shared.live).unknown.net = true;
        (0..100).for_each(|s| tick(&mut all, s, &[e]));
        lock(&shared.live).unknown.net = false;
        // The same rule keeps its clock.
        all.take(&rules);
        (100..200).for_each(|s| tick(&mut all, s, &[e]));
        let job = |on, value| Job::AutoAct { app: 1, on, value };
        assert_eq!(*sent.borrow(), [(169, job(true, 2048))]);
        // The control thread did not do it, so it is asked again after another minute.
        assert!(!all.all[&1].acting);
        (200..241).for_each(|s| tick(&mut all, s, &[e]));
        assert_eq!(sent.borrow().len(), 2);
        // Now it does. The app ends, which is no use at all; an empty list is not known.
        let acting = Some(Acting { since: 1, value: 1 });
        let acts = State {
            acting,
            ..state(net)
        };
        lock(&shared.rules).apps.insert(1, acts);
        let other = Entry {
            id: 9,
            ..Entry::default()
        };
        (241..400).for_each(|s| tick(&mut all, s, &[]));
        assert_eq!(sent.borrow().len(), 2);
        (400..700).for_each(|s| tick(&mut all, s, &[other]));
        assert_eq!(sent.borrow()[2].1, job(false, 0));
        // Another rule begins from the start, and none is watched without one.
        rules.apps.insert(1, state(RULE));
        all.take(&rules);
        assert_eq!((all.all[&1].run, all.all[&1].last), (0, None));
        all.take(&Rules::default());
        assert!(all.all.is_empty());
    }

    #[test]
    fn a_rule_reads_as_a_sentence() {
        let text = |of, limit, minutes, then| {
            Auto {
                of,
                limit,
                minutes,
                then,
            }
            .text()
        };
        assert_eq!(
            text(Of::Memory, 4096, 60, Then::Efficiency),
            "When memory is over 4 GB for 1 hour, use efficiency mode"
        );
        assert_eq!(
            text(Of::Disk, 20 << 10, 1, Then::Tell),
            "When disk use is over 20 MB/s for 1 minute, tell me"
        );
        assert_eq!(Of::Cpu.amount(1234), "12.3%");
        assert_eq!(Of::Memory.amount(4500), "4.4 GB");
    }

    #[test]
    fn what_a_rule_stores_can_be_translated() {
        use crate::lang::{stored, within, Lang};
        // To its end: a pattern with a value in place of the words adds less.
        let whole = |line: &str| {
            let more = within(Lang::Long, || stored(line).chars().count()) - line.chars().count();
            assert!(more >= line.chars().count() / 4, "{line}");
        };
        for of in [Of::Cpu, Of::Memory, Of::Disk, Of::Network] {
            for then in [Then::Tell, Then::Lower, Then::Efficiency] {
                for minutes in [1, 10, 60, 90, 120] {
                    let limit = 2500;
                    let auto = Auto {
                        of,
                        limit,
                        minutes,
                        then,
                    };
                    whole(&format!("Rule: {}", auto.text()));
                }
            }
        }
        let guards = [
            Guard::Own,
            Guard::Core,
            Guard::Critical,
            Guard::Security,
            Guard::NoPath,
            Guard::Refused,
        ];
        guards
            .iter()
            .for_each(|g| whole(&format!("Did: Nothing. {g}")));
        whole(&format!("Did: Nothing. {}", No::Other));
        whole("Did: Nothing, it had a low priority already");
        whole("Did: Told you");
        for n in [1, 2] {
            whole(&format!("Did: Lowered the priority of {}", processes(n)));
            whole(&format!(
                "Did: Turned on efficiency mode for {}",
                processes(n)
            ));
            whole(&format!("Undone: {} as before", processes(n)));
        }
    }

    #[test]
    fn a_rule_is_packed_and_unpacked_and_nonsense_is_not() {
        let a = Auto {
            of: Of::Network,
            limit: u32::MAX,
            minutes: 4095,
            then: Then::Efficiency,
        };
        assert_eq!(Auto::unpack(a.pack()), Some(a));
        let b = Auto {
            of: Of::Cpu,
            limit: 2500,
            minutes: 10,
            then: Then::Tell,
        };
        assert_eq!(Auto::unpack(b.pack()), Some(b));
        for v in [
            0,
            -1,
            i64::MIN,
            1 << 52 | b.pack(),
            5 | 1 << 4 | 1 << 8 | 1 << 20,
        ] {
            assert_eq!(Auto::unpack(v), None, "{v:x}");
        }
        // No action, no time, no limit.
        for v in [b.pack() & !0xF0, b.pack() & !0xF_FF00, b.pack() & 0xF_FFFF] {
            assert_eq!(Auto::unpack(v), None, "{v:x}");
        }
    }
}
