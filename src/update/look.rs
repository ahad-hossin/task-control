//! Looks for a new version once a day, if the user wants that, and says what Settings shows.
//!
//! A look only stores what it has found: nothing is downloaded before the user clicks. Ended in the
//! middle, it is due again. If `UpdateSeen` is noted and the news are not, the next look brings them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::fetch::{fetch, Failure, Wanted};
use super::load::{claim, finish, reason, Fetch, Gate};
use super::{
    is_on, offered, set, setting, verify, News, Now, Refused, Trust, LAST, LATER, MAX_NEWS, NEWS,
    ON,
};
use crate::place::Progress;
use crate::recorder::{lock, Notice, Shared};
use crate::setup::{self, UPDATE};
use crate::ui::WM_SETTINGS;

const DAY: i64 = 86_400;

/// What Settings shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// "Install Task Control to get updates."
    NotInstalled,
    Off,
    /// Also before the first look.
    Looking,
    NothingNew,
    /// `start` installs it. `later`: the user does not want to be reminded of this one.
    Ready {
        news: News,
        later: bool,
    },
    /// It cannot take over our history. The user gets it from `BASE` and installs it by hand.
    ByHand(News),
    /// `last`: it is being installed and cannot be cancelled any more.
    Downloading(Progress),
    /// A look or a download has failed, and why. `news`: `start` can be tried again.
    Failed {
        why: String,
        news: Option<News>,
    },
}

/// `None`: updates are not mentioned anywhere.
pub fn shown(shared: &Shared) -> Option<Shown> {
    let trust = Trust::real();
    (!trust.keys.is_empty()).then(|| shown_with(shared, &trust, setup::installed()))
}

fn shown_with(shared: &Shared, trust: &Trust, installed: bool) -> Shown {
    if !installed {
        return Shown::NotInstalled;
    }
    let failed = match &lock(&shared.update).now {
        Now::Loading(p) => return Shown::Downloading(*p),
        _ if !is_on(shared) => return Shown::Off,
        Now::Looking => return Shown::Looking,
        Now::Failed(why) => Some(why.clone()),
        Now::Idle => None,
    };
    let found = offered(shared, trust);
    if let Some(why) = failed {
        let news = found.and_then(|(news, offer)| offer.is_ok().then_some(news));
        return Shown::Failed { why, news };
    }
    match found {
        Some((news, Ok(()))) => {
            let later = setting(shared, LATER) == Some(news.version.to_string());
            Shown::Ready { news, later }
        }
        Some((news, Err(Refused::ByHand))) => Shown::ByHand(news),
        _ if last(shared).is_none() => Shown::Looking,
        _ => Shown::NothingNew,
    }
}

/// The user switches updates on or off.
pub fn switch(shared: &Shared, on: bool) {
    if let failed @ Now::Failed(_) = &mut lock(&shared.update).now {
        *failed = Now::Idle;
    }
    if on {
        set(shared, LAST, String::new()); // so it is due
    }
    set(shared, ON, u8::from(on).to_string());
    shared.post(WM_SETTINGS);
    if on {
        shared.look_now();
    }
}

/// "Later": the version that is offered now.
pub fn later(shared: &Shared) {
    hide(shared, &Trust::real());
}

fn hide(shared: &Shared, trust: &Trust) {
    if let Some((news, Ok(()))) = offered(shared, trust) {
        set(shared, LATER, news.version.to_string());
        shared.post(WM_SETTINGS);
    }
}

/// Once an hour and after `look_now`. Asks the network at most once a day, and only if the user
/// wants that. Blocks for up to 2 minutes.
pub(crate) fn daily(shared: &Shared) {
    if !setup::installed() {
        return;
    }
    {
        // What a download or an update has left, which may still be in use. None begins meanwhile.
        let state = lock(&shared.update);
        if !matches!(state.now, Now::Loading(_)) {
            let _ = setup::remove(UPDATE);
        }
    }
    let trust = Trust::real();
    if !trust.keys.is_empty() {
        look(shared, &trust, &fetch, unix_now());
    }
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() as i64)
}

fn last(shared: &Shared) -> Option<i64> {
    setting(shared, LAST)?.parse().ok()
}

fn look(shared: &Shared, trust: &Trust, fetch: Fetch, now: i64) {
    // Not before now: the clock was wrong then.
    let due = last(shared).is_none_or(|last| !(0..DAY).contains(&(now - last)));
    if !is_on(shared) || !due || claim(shared, Now::Looking).is_err() {
        return;
    }
    let goes_on = || is_on(shared) && !shared.wait_stop(Duration::ZERO);
    let mut text = Vec::new();
    let mut out = Gate {
        to: &mut text,
        go_on: |_| goes_on(),
    };
    let done = fetch(Wanted::News, MAX_NEWS, &mut out);
    if !goes_on() {
        return finish(shared, Ok(())); // whatever came, nobody wants to know
    }
    // Everything else would be the same in an hour.
    if done != Err(Failure::NoConnection) {
        set(shared, LAST, now.to_string());
    }
    match done
        .map_err(reason)
        .and_then(|()| keep(shared, trust, text))
    {
        Ok(new) => {
            finish(shared, Ok(()));
            if let Some(new) = new {
                shared.notify(new);
            }
        }
        Err(why) => finish(shared, Err(why)),
    }
}

/// Stores what GitHub has sent. Returns what to tell, once for each version.
fn keep(shared: &Shared, trust: &Trust, text: Vec<u8>) -> Result<Option<Notice>, String> {
    let (news, offer) = trust
        .judge(&text)
        .map_err(|why| format!("What GitHub sent cannot be used. {why}"))?;
    if offer == Err(Refused::Old) {
        // The usual case. What was found before stays: this may be older than that.
        return Ok(None);
    }
    let text = String::from_utf8(text).map_err(|e| e.to_string())?;
    let known = setting(shared, NEWS).and_then(|known| verify(known.as_bytes(), trust.keys));
    set(shared, NEWS, text);
    if known.is_some_and(|known| known.version >= news.version) {
        return Ok(None);
    }
    let what = match offer {
        Ok(()) => "Open Settings to install it.",
        Err(_) => "It has to be installed by hand. Settings says where to get it.",
    };
    Ok(Some(Notice::Say {
        title: format!("Task Control {} is available", news.version),
        text: what.into(),
        warning: false,
    }))
}

#[cfg(test)]
mod tests;
