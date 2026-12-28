//! What the user reads. Short, calm and plain: what happened, what it means, and what helps. No
//! blame and no fear, and next to every number one to compare it with.
//!
//! The facts are stored in English and compared here, so they are not marked: `lang::stored` shows
//! them. Titles and reasons are made when they are shown, in the language of the user.

use super::{Act, Alert, Cause, DAY};
use crate::ai::FlagState;
use crate::apps::runs_others;
use crate::hitch::{Summary, What};
use crate::lang;
use crate::ui::fmt;

// lang: no
/// The text of the fact "Runs" for a program that nobody sees. It cannot be opened again by hand.
pub(super) const HIDDEN: &str = "In the background, without a window";
/// Of the fact "Now", for a window that hung.
pub(super) const ANSWERS: &str = "It answers again";
pub(super) const ENDED: &str = "It has ended";
/// The fact that says what was busy when a game stuttered, and at how many of its stutters:
/// "Cloud Drive used the disk, 9 of 14".
pub(super) const BESIDE: &str = "At the same time";
/// In place of it: what was there nearly the whole time, so that nothing can be compared.
pub(super) const LASTING: &str = "Nearly all the time";
/// What is no app, as a fact.
const NO_APPS: [(What, &str); 5] = [
    (What::GameDisk, "The game read a lot from the disk"),
    (What::Vram, "The graphics memory was full"),
    (What::Memory, "This PC was almost out of memory"),
    (What::HotCpu, "The processor was close to its heat limit"),
    (
        What::HotGpu,
        "The graphics card was close to its heat limit",
    ),
];

/// The name of an alert about the heat of the processor. It is stored in English too.
pub(super) const PROCESSOR: &str = n!("The processor");

/// What was busy, as `BESIDE` has it. `app`: its name, if it is one.
pub(super) fn busy(what: What, app: &str) -> String {
    let part = match what {
        What::Cpu(_) => "processor",
        What::Disk(_) => "disk",
        What::Gpu(_) => "graphics card", // lang: no
        _ => {
            let is = NO_APPS.iter().find(|n| n.0 == what);
            return is.map_or("", |n| n.1).into();
        }
    };
    format!("{app} used the {part}") // lang: no
}

/// What was there nearly the whole time. `None` for an app, of which that is never said.
fn whole(what: What) -> Option<&'static str> {
    Some(match what {
        What::GameDisk => t!("The game read a lot from the disk nearly the whole time."),
        What::Vram => t!("The graphics memory was full nearly the whole time."),
        What::Memory => t!("This PC was almost out of memory nearly the whole time."),
        What::HotCpu => t!("The processor was close to its heat limit nearly the whole time."),
        What::HotGpu => t!("The graphics card was close to its heat limit nearly the whole time."),
        What::Cpu(_) | What::Disk(_) | What::Gpu(_) => return None,
    })
}

fn helps(what: What) -> &'static str {
    match what {
        What::GameDisk => t!("It was probably loading."),
        What::Vram => t!("Lower texture quality in the game often helps."),
        What::Memory => t!("Close other programs before you play."),
        What::HotCpu | What::HotGpu => t!("Check that air can get in and out."),
        What::Cpu(_) | What::Disk(_) | What::Gpu(_) => {
            t!("That is no proof, but it is worth playing once without it.")
        }
    }
}

/// `of these`: follows how often the picture stood still.
fn of_these(hits: &str, what: What, app: &str) -> String {
    match what {
        What::Cpu(_) => tf!(
            "{hits} of these came while {app} used the processor.",
            hits = hits,
            app = app
        ),
        What::Disk(_) => tf!(
            "{hits} of these came while {app} used the disk.",
            hits = hits,
            app = app
        ),
        What::Gpu(_) => tf!(
            "{hits} of these came while {app} used the graphics card.",
            hits = hits,
            app = app
        ),
        What::GameDisk => tf!(
            "{hits} of these came while the game read a lot from the disk.",
            hits = hits
        ),
        What::Vram => tf!(
            "{hits} of these came while the graphics memory was full.",
            hits = hits
        ),
        What::Memory => tf!(
            "{hits} of these came while this PC was almost out of memory.",
            hits = hits
        ),
        What::HotCpu => tf!(
            "{hits} of these came while the processor was close to its heat limit.",
            hits = hits
        ),
        What::HotGpu => tf!(
            "{hits} of these came while the graphics card was close to its heat limit.",
            hits = hits
        ),
    }
}

/// `of them`: stands below the number of stutters.
fn of_them(hits: u32, what: What, app: &str) -> String {
    match what {
        What::Cpu(_) => tf!(
            "{hits} of them came while {app} used the processor.",
            hits = hits,
            app = app
        ),
        What::Disk(_) => tf!(
            "{hits} of them came while {app} used the disk.",
            hits = hits,
            app = app
        ),
        What::Gpu(_) => tf!(
            "{hits} of them came while {app} used the graphics card.",
            hits = hits,
            app = app
        ),
        What::GameDisk => tf!(
            "{hits} of them came while the game read a lot from the disk.",
            hits = hits
        ),
        What::Vram => tf!(
            "{hits} of them came while the graphics memory was full.",
            hits = hits
        ),
        What::Memory => tf!(
            "{hits} of them came while this PC was almost out of memory.",
            hits = hits
        ),
        What::HotCpu => tf!(
            "{hits} of them came while the processor was close to its heat limit.",
            hits = hits
        ),
        What::HotGpu => tf!(
            "{hits} of them came while the graphics card was close to its heat limit.",
            hits = hits
        ),
    }
}

/// What was found out about the stutters of a play, for the details of the game.
pub(crate) fn beside(play: &Summary, name: impl Fn(u32) -> Option<String>) -> Option<String> {
    let Some(blame) = play.blame else {
        return whole(play.lasting?).map(str::to_owned);
    };
    let app = match blame.what.app() {
        Some(app) => name(app)?,
        None => String::new(),
    };
    Some(of_them(blame.hits, blame.what, &app))
}

/// "14 minutes", "2 hours", as a fact.
pub(super) fn span(secs: i64) -> String {
    let (n, unit) = match secs {
        ..=1 => (1, "second"),
        2..=119 => (secs, "second"),
        120..=7199 => (secs / 60, "minute"),
        7200..=172_799 => (secs / 3600, "hour"),
        _ => (secs / DAY, "day"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// What `span` wrote, as it is shown.
fn shown_span(text: &str) -> String {
    let parts = text.split_once(' ');
    let Some((n, unit)) = parts.and_then(|(n, unit)| Some((n.parse::<u64>().ok()?, unit))) else {
        return text.into();
    };
    match unit.trim_end_matches('s') {
        "second" => tn!(n, "{n} second", "{n} seconds"),
        "minute" => tn!(n, "{n} minute", "{n} minutes"),
        "hour" => tn!(n, "{n} hour", "{n} hours"),
        "day" => tn!(n, "{n} day", "{n} days"),
        _ => text.into(),
    }
}

/// In what time something happened more than once.
enum Within {
    Today,
    ADay,
    Days(i64),
}

fn within(a: &Alert) -> Within {
    let today = fmt::day_start(super::unix_now());
    let days = (a.last - a.first).max(0) / DAY;
    match (today, days) {
        (Some(day), _) if a.first >= day => Within::Today,
        (_, 0) => Within::ADay,
        _ => Within::Days(days + 1),
    }
}

pub(super) fn percent(v: u64) -> String {
    format!("{}%", (v + 50) / 100)
}

/// The most it was, as a round number above it.
fn under(cause: Cause, v: u64) -> String {
    match cause {
        Cause::Cpu => format!("{}%", v / 100 + 1),
        _ => format!("{} MB", v / 1024 + 1), // lang: no
    }
}

fn size(kb: u64) -> String {
    fmt::bytes(kb.saturating_mul(1024))
}

/// What `text` says of `NO_APPS`.
fn no_app(text: &str) -> Option<What> {
    NO_APPS.iter().find(|n| n.1 == text).map(|n| n.0)
}

impl Alert {
    fn fact(&self, name: &str) -> Option<&str> {
        let mut facts = self.facts.iter();
        facts.find(|f| f.0 == name).map(|f| &*f.1)
    }

    /// Its program can be started by hand, as the user once did.
    fn opens(&self) -> bool {
        let Some(path) = self.path.as_ref().filter(|_| self.app.is_some()) else {
            return false;
        };
        let low = path.to_lowercase();
        // An app of the Store is started by Windows and not from its file.
        low.contains('\\')
            && low.ends_with(".exe")
            && !low.contains(r"\windowsapps\")
            && !runs_others(path)
            && self.fact("Runs") != Some(HIDDEN) // lang: no
    }

    /// Of a game that stuttered: something fits, so nobody has to look for a driver.
    pub fn explained(&self) -> bool {
        self.fact(BESIDE).or(self.fact(LASTING)).is_some()
    }

    fn hosts(&self) -> bool {
        self.cause == Cause::Unsafe && self.fact("Leads to").is_some() // lang: no
    }

    /// Its name as it is shown: only that of the processor is a word of ours.
    pub fn who(&self) -> &str {
        match self.cause == Cause::Hot && self.name == PROCESSOR {
            true => lang::get(PROCESSOR),
            false => &self.name,
        }
    }

    /// What was busy, read back from what `busy` wrote, and the name of the app.
    fn busy_with<'a>(&self, text: &'a str) -> Option<(What, &'a str)> {
        let Some(app) = self.usual else {
            return no_app(text).map(|what| (what, ""));
        };
        let app = u32::try_from(app).ok()?;
        let all = [What::Cpu(app), What::Disk(app), What::Gpu(app)];
        let mut all = all.into_iter();
        all.find_map(|what| Some((what, text.strip_suffix(&*busy(what, ""))?)))
    }

    /// The title of what happened more than once.
    fn times(&self) -> String {
        let (name, n) = (&self.name, self.count);
        match (self.cause, within(self)) {
            (Cause::NotResponding, Within::Today) => {
                tf!(
                    "{name} stopped answering {n} times today",
                    name = name,
                    n = n
                )
            }
            (Cause::NotResponding, Within::ADay) => {
                tf!(
                    "{name} stopped answering {n} times in a day",
                    name = name,
                    n = n
                )
            }
            (Cause::NotResponding, Within::Days(days)) => tf!(
                "{name} stopped answering {n} times in {days} days",
                name = name,
                n = n,
                days = days
            ),
            (Cause::Restarted, Within::Today) => {
                tf!("Windows stopped by itself {n} times today", n = n)
            }
            (Cause::Restarted, Within::ADay) => {
                tf!("Windows stopped by itself {n} times in a day", n = n)
            }
            (Cause::Restarted, Within::Days(days)) => tf!(
                "Windows stopped by itself {n} times in {days} days",
                n = n,
                days = days
            ),
            (_, Within::Today) => tf!("{name} crashed {n} times today", name = name, n = n),
            (_, Within::ADay) => tf!("{name} crashed {n} times in a day", name = name, n = n),
            (_, Within::Days(days)) => tf!(
                "{name} crashed {n} times in {days} days",
                name = name,
                n = n,
                days = days
            ),
        }
    }

    /// One sentence that says what happened: "Photo Editor crashed 3 times today".
    pub fn title(&self) -> String {
        let name = self.who();
        let many = self.count > 1;
        let full = self.fact("Full in").and_then(|f| f.split_once(' ')); // lang: no
                                                                         // It is the title of a balloon too, where the longer ones of `times` are cut.
                                                                         // lang: max 63
        match self.cause {
            Cause::Crash | Cause::Restarted if many => self.times(),
            Cause::Crash => tf!("{name} crashed", name = name),
            Cause::NotResponding if self.live => tf!("{name} is not answering", name = name),
            Cause::NotResponding if many => self.times(),
            Cause::NotResponding => tf!("{name} did not answer for a while", name = name),
            Cause::Cpu if self.live => tf!("{name} keeps the processor busy", name = name),
            Cause::Cpu => tf!("{name} kept the processor busy", name = name),
            Cause::Memory => match (self.usual, self.live) {
                (Some(_), true) => tf!("{name} takes more and more memory", name = name),
                (Some(_), false) => tf!("{name} took more and more memory", name = name),
                (None, true) => t!("This PC is almost out of memory").into(),
                (None, false) => t!("This PC was almost out of memory").into(),
            },
            Cause::Disk if self.live => tf!("{name} writes a lot to the disk", name = name),
            Cause::Disk => tf!("{name} wrote a lot to the disk", name = name),
            Cause::Upload if self.live => tf!("{name} sends a lot to the internet", name = name),
            Cause::Upload => tf!("{name} sent a lot to the internet", name = name),
            Cause::Hot if self.live => tf!("{name} is very hot", name = name),
            Cause::Hot => tf!("{name} was very hot", name = name),
            Cause::DiskFull => match full {
                Some((n, "hours")) => {
                    tf!("{name} will be full in {n} hours", name = name, n = n)
                }
                Some((n, _)) => tf!("{name} will be full in {n} days", name = name, n = n),
                None => tf!("{name} is almost full", name = name),
            },
            Cause::DiskHealth => tf!("{name} reports a problem", name = name),
            Cause::Restarted => t!("Windows stopped without shutting down").into(),
            Cause::Unsafe if self.hosts() => t!("The way to a web address was changed").into(),
            Cause::Unsafe => tf!("{name} is new, and nobody has signed it", name = name),
            Cause::Stutter if many => tf!("{name} stuttered again", name = name),
            Cause::Stutter => tf!("{name} stuttered", name = name),
        }
    }

    /// Why this is told, and what it means for the user, in one or two plain sentences.
    pub fn why(&self) -> String {
        let value = self.value.unwrap_or(0);
        let lasted = self.fact("For"); // lang: no
        let time = match lasted {
            Some(time) => shown_span(time),
            None => t!("some time").into(),
        };
        match self.cause {
            Cause::Crash if self.count >= 3 => t!(
                "It closed because of an error, again and again. An update, or installing it \
                 again, often helps."
            )
            .into(),
            Cause::Crash => t!(
                "It closed because of an error. Once in a while this is nothing to worry about."
            )
            .into(),
            Cause::NotResponding if self.live => t!(
                "Often it only needs more time. If you end it, what you have not saved in it is \
                 lost."
            )
            .into(),
            Cause::NotResponding => {
                let now = self.fact("Now"); // lang: no
                let now = match now {
                    Some(ENDED) => t!("It has ended since."),
                    _ => t!("It answers again, so there is nothing to do."),
                };
                let still = tf!("It did not react for {time}.", time = time);
                format!("{still} {now}")
            }
            Cause::Cpu => {
                let uses = self.uses(value, &time);
                let stuck = t!("You were not working in it, so it may be stuck.");
                format!("{uses} {stuck}")
            }
            Cause::Memory => match self.usual {
                Some(before) => tf!(
                    "It grew from {before} to {now} in {time} and gave nothing back. Opening it \
                     again frees that memory.",
                    before = size(before),
                    now = size(value),
                    time = time
                ),
                None => {
                    let free = self.fact("Free"); // lang: no
                    let free = match free {
                        Some(free) => {
                            tf!(
                                "{free} is free, so everything can become slow.",
                                free = free
                            )
                        }
                        None => t!("Very little is free, so everything can become slow.").into(),
                    };
                    let most = tf!(
                        "{name} uses the most: {size}.",
                        name = self.name,
                        size = size(value)
                    );
                    format!("{free} {most}")
                }
            },
            Cause::Disk => {
                let writes = self.uses(value, &time);
                format!("{writes} {}", t!("You were not working in it."))
            }
            Cause::Upload => {
                let sends = self.uses(value, &time);
                let block = t!(
                    "If you did not ask it to send or save something online, block its network."
                );
                format!("{sends} {block}")
            }
            Cause::Hot => {
                let mut all = tf!(
                    "{temperature} for {time}; it should stay under {limit}.",
                    temperature = fmt::temp(value),
                    time = time,
                    limit = fmt::temp(self.usual.unwrap_or(value))
                );
                let most = self.fact("Used most by"); // lang: no
                if let Some(app) = most {
                    all = format!("{all} {}", tf!("{app} uses it the most.", app = app));
                }
                let dust = t!("Often dust or something in front of the air holes is the reason.");
                format!("{all} {dust}")
            }
            Cause::DiskFull => tf!(
                "{free} of {total} are free. Windows needs some room for its updates and for \
                 itself.",
                free = size(value),
                total = size(self.usual.unwrap_or(0))
            ),
            Cause::DiskHealth => t!(
                "It may stop working one day. Copy your important files to another disk now; \
                 after that there is time for everything else."
            )
            .into(),
            Cause::Restarted if self.count >= 3 => t!(
                "This happens too often to be chance. The cable, the power supply, heat or a \
                 driver can be the reason."
            )
            .into(),
            Cause::Restarted => t!(
                "This happens after a power cut, or when Windows itself has an error. Once in a \
                 while it is nothing to worry about."
            )
            .into(),
            Cause::Unsafe if self.hosts() => tf!(
                "{address} now leads to a place that was set on this PC. If you or your company \
                 did not do that, it can show you a false page.",
                address = self.name
            ),
            Cause::Unsafe => {
                let starts = self.fact("Starts"); // lang: no
                let what = match starts {
                    Some(_) => {
                        t!("It starts together with Windows, and it does not say who made it.")
                    }
                    None => t!(
                        "It runs from a folder where programs do not belong, and it does not say \
                         who made it."
                    ),
                };
                let keep =
                    t!("If you have just installed it, keep it. If you do not know it, stop it.");
                format!("{what} {keep}")
            }
            Cause::Stutter => {
                let still = tf!("The picture stood still for a moment {n} times.", n = value);
                format!("{still} {}", self.reason())
            }
        }
    }

    /// What an app uses, compared with what is usual for it.
    fn uses(&self, value: u64, time: &str) -> String {
        match self.cause {
            Cause::Cpu => match (self.live, self.usual) {
                (true, Some(v)) => tf!(
                    "It uses {share} of the processor for {time}; usually under {most}.",
                    share = percent(value),
                    time = time,
                    most = under(self.cause, v)
                ),
                (true, None) => tf!(
                    "It uses {share} of the processor for {time}; it is new on this PC.",
                    share = percent(value),
                    time = time
                ),
                (false, Some(v)) => tf!(
                    "It used {share} of the processor for {time}; usually under {most}.",
                    share = percent(value),
                    time = time,
                    most = under(self.cause, v)
                ),
                (false, None) => tf!(
                    "It used {share} of the processor for {time}; it is new on this PC.",
                    share = percent(value),
                    time = time
                ),
            },
            Cause::Disk => match (self.live, self.usual) {
                (true, Some(v)) => tf!(
                    "It writes {size} every second for {time}; usually under {most}.",
                    size = size(value),
                    time = time,
                    most = under(self.cause, v)
                ),
                (true, None) => tf!(
                    "It writes {size} every second for {time}; it is new on this PC.",
                    size = size(value),
                    time = time
                ),
                (false, Some(v)) => tf!(
                    "It wrote {size} every second for {time}; usually under {most}.",
                    size = size(value),
                    time = time,
                    most = under(self.cause, v)
                ),
                (false, None) => tf!(
                    "It wrote {size} every second for {time}; it is new on this PC.",
                    size = size(value),
                    time = time
                ),
            },
            _ => match (self.live, self.usual) {
                (true, Some(v)) => tf!(
                    "It sends {size} every second for {time}; usually under {most}.",
                    size = size(value),
                    time = time,
                    most = under(self.cause, v)
                ),
                (true, None) => tf!(
                    "It sends {size} every second for {time}; it is new on this PC.",
                    size = size(value),
                    time = time
                ),
                (false, Some(v)) => tf!(
                    "It sent {size} every second for {time}; usually under {most}.",
                    size = size(value),
                    time = time,
                    most = under(self.cause, v)
                ),
                (false, None) => tf!(
                    "It sent {size} every second for {time}; it is new on this PC.",
                    size = size(value),
                    time = time
                ),
            },
        }
    }

    /// Why a game stuttered, and what helps.
    fn reason(&self) -> String {
        if let Some((busy, part)) = self.fact(BESIDE).and_then(|b| b.rsplit_once(", ")) {
            if let Some((what, app)) = self.busy_with(busy) {
                let hits = part.split(' ').next().unwrap_or_default();
                return format!("{} {}", of_these(hits, what, app), helps(what));
            }
        } else if let Some(what) = self.fact(LASTING).and_then(no_app) {
            if let Some(whole) = whole(what) {
                return format!("{whole} {}", helps(what));
            }
        }
        t!(
            "Nothing measured here fits. It can be the game itself or a driver. The driver check \
             can tell more while you play."
        )
        .into()
    }

    /// What can be done about it now, the recommended one first. After a decision only `Details`.
    ///
    /// `Later` of a window that hangs means to wait for it. `Normal` of `Restarted` means that it
    /// was seen: the next time is told again. There is nothing to end for `Stutter`: the play is over,
    /// and beside the name of the game nobody would know what is ended.
    pub fn acts(&self) -> Vec<Act> {
        use Act::*;
        if matches!(self.state, FlagState::Kept | FlagState::Acted) {
            return vec![Details];
        }
        let app = self.app.is_some();
        let again = self.opens();
        let of = |all: &[(Act, bool)]| {
            let all = all.iter().filter(|a| a.1);
            all.map(|a| a.0).collect::<Vec<_>>()
        };
        match self.cause {
            Cause::Crash => of(&[(Open, again), (Details, true), (Normal, true)]),
            Cause::NotResponding if self.live => of(&[(Later, true), (End, app), (Restart, again)]),
            Cause::Cpu if self.live => of(&[(End, app), (LowerPriority, app), (Normal, true)]),
            Cause::Memory if self.live => {
                of(&[(Restart, again), (End, app && !again), (Normal, true)])
            }
            Cause::Disk if self.live => of(&[(End, app), (Details, true), (Normal, true)]),
            Cause::Upload => of(&[(Block, app), (Details, true), (Normal, true)]),
            Cause::Hot if self.live => of(&[(End, app), (SetLimit, true), (Normal, true)]),
            Cause::NotResponding | Cause::Cpu | Cause::Memory | Cause::Disk | Cause::Hot => {
                of(&[(Details, true), (Normal, true)])
            }
            Cause::DiskFull => of(&[(Storage, true), (Later, true)]),
            Cause::DiskHealth => of(&[(Details, true), (Later, true)]),
            Cause::Restarted | Cause::Stutter => of(&[(Details, true), (Normal, true)]),
            // A driver, or the hosts file, is no app.
            Cause::Unsafe => of(&[(Disable, app), (End, app), (Details, !app), (Normal, true)]),
        }
    }
}
