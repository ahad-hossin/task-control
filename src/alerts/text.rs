//! What the user reads. Short, calm and plain: what happened, what it means, and what helps. No
//! blame and no fear, and next to every number one to compare it with.

use super::{Act, Alert, Cause, DAY};
use crate::ai::FlagState;
use crate::apps::runs_others;
use crate::hitch::{Summary, What};
use crate::ui::fmt;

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
/// What is no app: how it is said, and what helps.
const NO_APPS: [(What, &str, &str); 5] = [
    (
        What::GameDisk,
        "The game read a lot from the disk",
        "It was probably loading.",
    ),
    (
        What::Vram,
        "The graphics memory was full",
        "Lower texture quality in the game often helps.",
    ),
    (
        What::Memory,
        "This PC was almost out of memory",
        "Close other programs before you play.",
    ),
    (
        What::HotCpu,
        "The processor was close to its heat limit",
        AIR,
    ),
    (
        What::HotGpu,
        "The graphics card was close to its heat limit",
        AIR,
    ),
];
const AIR: &str = "Check that air can get in and out.";

/// What was busy, as `BESIDE` has it. `app`: its name, if it is one.
pub(super) fn busy(what: What, app: &str) -> String {
    let part = match what {
        What::Cpu(_) => "processor",
        What::Disk(_) => "disk",
        What::Gpu(_) => "graphics card",
        _ => {
            let is = NO_APPS.iter().find(|n| n.0 == what);
            return is.map_or("", |n| n.1).into();
        }
    };
    format!("{app} used the {part}")
}

/// The same in the middle of a sentence, but for the name of an app.
fn inside(busy: &str) -> String {
    busy[..1].to_lowercase() + &busy[1..]
}

/// What was found out about the stutters of a play, for the details of the game.
pub(crate) fn beside(play: &Summary, name: impl Fn(u32) -> Option<String>) -> Option<String> {
    let Some(blame) = play.blame else {
        let what = play.lasting?;
        return Some(format!("{} nearly the whole time.", busy(what, "")));
    };
    let busy = match blame.what.app() {
        Some(app) => busy(blame.what, &name(app)?),
        None => inside(&busy(blame.what, "")),
    };
    Some(format!("{} of them came while {busy}.", blame.hits))
}

/// "14 minutes", "2 hours".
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

/// "3 times today", "5 times in 4 days".
fn times(a: &Alert) -> String {
    let today = fmt::day_start(super::unix_now());
    let days = (a.last - a.first).max(0) / DAY;
    match (today, days) {
        (Some(day), _) if a.first >= day => format!("{} times today", a.count),
        (_, 0) => format!("{} times in a day", a.count),
        _ => format!("{} times in {} days", a.count, days + 1),
    }
}

pub(super) fn percent(v: u64) -> String {
    format!("{}%", (v + 50) / 100)
}

/// The most it was, as a round number above it.
fn under(cause: Cause, v: u64) -> String {
    match cause {
        Cause::Cpu => format!("usually under {}%", v / 100 + 1),
        _ => format!("usually under {} MB", v / 1024 + 1),
    }
}

fn size(kb: u64) -> String {
    fmt::bytes(kb.saturating_mul(1024))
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
            && self.fact("Runs") != Some(HIDDEN)
    }

    /// Of a game that stuttered: something fits, so nobody has to look for a driver.
    pub fn explained(&self) -> bool {
        self.fact(BESIDE).or(self.fact(LASTING)).is_some()
    }

    fn hosts(&self) -> bool {
        self.cause == Cause::Unsafe && self.fact("Leads to").is_some()
    }

    /// One sentence that says what happened: "Photo Editor crashed 3 times today".
    pub fn title(&self) -> String {
        let name = &self.name;
        let many = self.count > 1;
        match self.cause {
            Cause::Crash if many => format!("{name} crashed {}", times(self)),
            Cause::Crash => format!("{name} crashed"),
            Cause::NotResponding if self.live => format!("{name} is not answering"),
            Cause::NotResponding if many => format!("{name} stopped answering {}", times(self)),
            Cause::NotResponding => format!("{name} did not answer for a while"),
            Cause::Cpu if self.live => format!("{name} keeps the processor busy"),
            Cause::Cpu => format!("{name} kept the processor busy"),
            Cause::Memory => match (self.usual, self.live) {
                (Some(_), true) => format!("{name} takes more and more memory"),
                (Some(_), false) => format!("{name} took more and more memory"),
                (None, true) => "This PC is almost out of memory".into(),
                (None, false) => "This PC was almost out of memory".into(),
            },
            Cause::Disk if self.live => format!("{name} writes a lot to the disk"),
            Cause::Disk => format!("{name} wrote a lot to the disk"),
            Cause::Upload if self.live => format!("{name} sends a lot to the internet"),
            Cause::Upload => format!("{name} sent a lot to the internet"),
            Cause::Hot if self.live => format!("{name} is very hot"),
            Cause::Hot => format!("{name} was very hot"),
            Cause::DiskFull => match self.fact("Full in") {
                Some(days) => format!("{name} will be full in {days}"),
                None => format!("{name} is almost full"),
            },
            Cause::DiskHealth => format!("{name} reports a problem"),
            Cause::Restarted if many => format!("Windows stopped by itself {}", times(self)),
            Cause::Restarted => "Windows stopped without shutting down".into(),
            Cause::Unsafe if self.hosts() => "The way to a web address was changed".into(),
            Cause::Unsafe => format!("{name} is new, and nobody has signed it"),
            Cause::Stutter if many => format!("{name} stuttered again"),
            Cause::Stutter => format!("{name} stuttered"),
        }
    }

    /// Why this is told, and what it means for the user, in one or two plain sentences.
    pub fn why(&self) -> String {
        let value = self.value.unwrap_or(0);
        let time = self.fact("For").unwrap_or("some time");
        let (uses, writes, sends) = match self.live {
            true => ("uses", "writes", "sends"),
            false => ("used", "wrote", "sent"),
        };
        let usual = match self.usual {
            Some(v) => under(self.cause, v),
            None => "it is new on this PC".into(),
        };
        match self.cause {
            Cause::Crash if self.count >= 3 => {
                "It closed because of an error, again and again. An update, or installing it \
                 again, often helps."
                    .into()
            }
            Cause::Crash => {
                "It closed because of an error. Once in a while this is nothing to worry about."
                    .into()
            }
            Cause::NotResponding if self.live => {
                "Often it only needs more time. If you end it, what you have not saved in it is \
                 lost."
                    .into()
            }
            Cause::NotResponding => {
                let now = match self.fact("Now") {
                    Some(ENDED) => "It has ended since.",
                    _ => "It answers again, so there is nothing to do.",
                };
                format!("It did not react for {time}. {now}")
            }
            Cause::Cpu => format!(
                "It {uses} {} of the processor for {time}; {usual}. You were not working in it, \
                 so it may be stuck.",
                percent(value)
            ),
            Cause::Memory => match self.usual {
                Some(before) => format!(
                    "It grew from {} to {} in {time} and gave nothing back. Opening it again \
                     frees that memory.",
                    size(before),
                    size(value)
                ),
                None => {
                    let free = self.fact("Free").unwrap_or("Very little");
                    format!(
                        "{free} is free, so everything can become slow. {} uses the most: {}.",
                        self.name,
                        size(value)
                    )
                }
            },
            Cause::Disk => format!(
                "It {writes} {} every second for {time}; {usual}. You were not working in it.",
                size(value)
            ),
            Cause::Upload => format!(
                "It {sends} {} every second for {time}; {usual}. If you did not ask it to send \
                 or save something online, block its network.",
                size(value)
            ),
            Cause::Hot => {
                let by = match self.fact("Used most by") {
                    Some(app) => format!(" {app} uses it the most."),
                    None => String::new(),
                };
                format!(
                    "{} for {time}; it should stay under {}.{by} Often dust or something in \
                     front of the air holes is the reason.",
                    fmt::temp(value),
                    fmt::temp(self.usual.unwrap_or(value))
                )
            }
            Cause::DiskFull => format!(
                "{} of {} are free. Windows needs some room for its updates and for itself.",
                size(value),
                size(self.usual.unwrap_or(0))
            ),
            Cause::DiskHealth => {
                "It may stop working one day. Copy your important files to another disk now; \
                 after that there is time for everything else."
                    .into()
            }
            Cause::Restarted if self.count >= 3 => {
                "This happens too often to be chance. The cable, the power supply, heat or a \
                 driver can be the reason."
                    .into()
            }
            Cause::Restarted => {
                "This happens after a power cut, or when Windows itself has an error. Once in a \
                 while it is nothing to worry about."
                    .into()
            }
            Cause::Unsafe if self.hosts() => format!(
                "{} now leads to a place that was set on this PC. If you or your company did not \
                 do that, it can show you a false page.",
                self.name
            ),
            Cause::Unsafe => {
                let what = match (self.fact("Starts"), self.fact("Place")) {
                    (Some(_), _) => "It starts together with Windows",
                    _ => "It runs from a folder where programs do not belong",
                };
                format!(
                    "{what}, and it does not say who made it. If you have just installed it, keep \
                     it. If you do not know it, stop it."
                )
            }
            Cause::Stutter => {
                let still = format!("The picture stood still for a moment {value} times.");
                let beside = self.fact(BESIDE).and_then(|b| b.rsplit_once(", "));
                let lasting = self.fact(LASTING);
                if let Some(n) = NO_APPS
                    .iter()
                    .find(|n| beside.is_none() && lasting == Some(n.1))
                {
                    return format!("{still} {} nearly the whole time. {}", n.1, n.2);
                }
                let Some((busy, part)) = beside else {
                    return format!(
                        "{still} Nothing measured here fits. It can be the game itself or a driver. \
                         The driver check can tell more while you play."
                    );
                };
                let hits = part.split(' ').next().unwrap_or_default();
                let known = NO_APPS.iter().find(|n| n.1 == busy && self.usual.is_none());
                let (busy, helps) = match known {
                    Some((_, busy, helps)) => (inside(busy), *helps),
                    None => (
                        busy.into(),
                        "That is no proof, but it is worth playing once without it.",
                    ),
                };
                format!("{still} {hits} of these came while {busy}. {helps}")
            }
        }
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
