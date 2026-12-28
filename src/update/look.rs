//! Looks for a new version once a day, if the user wants that, or when the user asks for it, and says
//! what Settings shows.
//!
//! A look only stores what it has found: nothing is downloaded before the user clicks. Ended in the
//! middle, it is due again. If `UpdateSeen` is noted and the news are not, the next look brings them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::fetch::{fetch, Failure, Wanted};
use super::load::{cancel, claim, finish, reason, Fetch, Gate};
use super::{
    is_on, is_shown, offered, set, setting, verify, News, Now, Refused, Trust, Version, LAST,
    LATER, MAX_NEWS, MISSED, NEWS, ON, ONCE, TRIED,
};
use crate::lang;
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
    ByHand {
        news: News,
        later: bool,
    },
    /// `last`: it is being installed and cannot be cancelled any more.
    Downloading(Progress),
    /// `why` something has failed, in full. With `news` it was the installation of that, and `start`
    /// can be tried again. Without, it was a look: what was found before is shown instead.
    Failed {
        why: String,
        news: Option<News>,
    },
}

impl Shown {
    /// There is a new version, and the user has not put it off.
    pub fn is_new(&self) -> bool {
        matches!(
            self,
            Shown::Ready { later: false, .. }
                | Shown::ByHand { later: false, .. }
                | Shown::Failed { news: Some(_), .. }
        )
    }
}

/// `None`: updates are not mentioned anywhere.
pub fn shown(shared: &Shared) -> Option<Shown> {
    let trust = Trust::real();
    (!trust.keys.is_empty()).then(|| shown_with(shared, &trust, installed()))
}

fn installed() -> bool {
    // A test has no installed copy.
    setup::installed() || cfg!(test)
}

fn shown_with(shared: &Shared, trust: &Trust, installed: bool) -> Shown {
    if !installed {
        return Shown::NotInstalled;
    }
    let failed = match &lock(&shared.update).now {
        Now::Loading(p) => return Shown::Downloading(*p),
        _ if !is_shown(shared) => return Shown::Off,
        Now::Asked | Now::Looking => return Shown::Looking,
        Now::Failed(why) => Some((why.clone(), true)),
        Now::NotLooked(why) => Some((lang::stored(why).into(), false)),
        Now::Idle => None,
    };
    let found = offered(shared, trust);
    let later = |news: &News| setting(shared, LATER) == Some(news.version.to_string());
    match (failed, found) {
        (Some((why, true)), found) => {
            let news = found.and_then(|(news, offer)| offer.is_ok().then_some(news));
            Shown::Failed { why, news }
        }
        // This copy was closed for it and is back.
        (_, Some((news, Ok(())))) if setting(shared, TRIED) == Some(news.version.to_string()) => {
            Shown::Failed {
                why: t!("The installation did not finish. Task Control is as it was before.")
                    .into(),
                news: Some(news),
            }
        }
        (_, Some((news, Ok(())))) => {
            let later = later(&news);
            Shown::Ready { news, later }
        }
        (_, Some((news, Err(Refused::ByHand)))) => {
            let later = later(&news);
            Shown::ByHand { news, later }
        }
        (Some((why, false)), _) => Shown::Failed { why, news: None },
        _ if looked(shared).is_none() => match is_on(shared) {
            true => Shown::Looking,
            false => Shown::Off,
        },
        _ => match setting(shared, MISSED).filter(|why| !why.is_empty()) {
            Some(why) => Shown::Failed {
                why: lang::stored(&why).into(),
                news: None,
            },
            None => Shown::NothingNew,
        },
    }
}

/// "Check now": looks once, whatever was looked for today. Updates that are off stay off.
pub fn check(shared: &Shared) {
    if !installed() || claim(shared, Now::Asked).is_err() {
        return; // it looks or loads already
    }
    if !is_on(shared) {
        set(shared, ONCE, "1".into());
    }
    shared.look_now();
}

/// The user switches updates on or off.
pub fn switch(shared: &Shared, on: bool) {
    forget_failure(shared);
    set(shared, ONCE, "0".into());
    if on {
        set(shared, LAST, String::new()); // so it is due
    } else {
        cancel(shared);
    }
    set(shared, ON, u8::from(on).to_string());
    shared.post(WM_SETTINGS);
    if on {
        shared.look_now();
    }
}

fn forget_failure(shared: &Shared) {
    if let failed @ (Now::Failed(_) | Now::NotLooked(_)) = &mut lock(&shared.update).now {
        *failed = Now::Idle;
    }
    if setting(shared, TRIED).is_some_and(|tried| !tried.is_empty()) {
        set(shared, TRIED, String::new());
    }
}

/// This version has just come by an update: what is new in it, line by line. Said only once.
pub fn arrived(shared: &Shared) -> Option<Vec<String>> {
    let ours = Version::ours();
    if setting(shared, TRIED)? != ours.to_string() {
        return None;
    }
    set(shared, TRIED, String::new());
    let news = setting(shared, NEWS).and_then(|text| verify(text.as_bytes(), Trust::real().keys));
    let news = news.filter(|news| news.version == ours);
    Some(news.map_or(Vec::new(), |news| news.new))
}

/// "Later": the version that is offered now.
pub fn later(shared: &Shared) {
    hide(shared, &Trust::real());
}

fn hide(shared: &Shared, trust: &Trust) {
    if let Some((news, Ok(()) | Err(Refused::ByHand))) = offered(shared, trust) {
        forget_failure(shared);
        set(shared, LATER, news.version.to_string());
        shared.post(WM_SETTINGS);
    }
}

/// Once an hour and after `look_now`. Asks the network at most once a day, and only if the user
/// wants that, or when `check` was called. Blocks for up to 2 minutes.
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

/// When GitHub was asked last, in Unix seconds. `None` before the first answer.
pub fn looked(shared: &Shared) -> Option<i64> {
    setting(shared, LAST)?.parse().ok()
}

fn look(shared: &Shared, trust: &Trust, fetch: Fetch, now: i64) {
    // Not before now: the clock was wrong then.
    let due = looked(shared).is_none_or(|last| !(0..DAY).contains(&(now - last)));
    let asked = {
        let mut state = lock(&shared.update);
        let asked = matches!(state.now, Now::Asked);
        if asked {
            state.now = Now::Looking;
        }
        asked
    };
    if !asked && (!is_on(shared) || !due || claim(shared, Now::Looking).is_err()) {
        return;
    }
    // Switching updates off cancels it.
    let goes_on = || !lock(&shared.update).cancel && !shared.wait_stop(Duration::ZERO);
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
    let offline = done == Err(Failure::NoConnection);
    if !offline {
        set(shared, LAST, now.to_string());
    }
    // The reason is stored, so it is English until `shown_with`.
    let kept = done
        .map_err(|failure| {
            lang::english(|| match failure {
                Failure::NotFound => t!("No new version is published.").into(),
                failure => reason(failure),
            })
        })
        .and_then(|()| keep(shared, trust, text));
    if !offline {
        let why = kept.as_ref().err().cloned().unwrap_or_default();
        set(shared, MISSED, why);
    }
    match kept {
        Ok(new) => {
            finish(shared, Ok(()));
            if let Some(new) = new {
                shared.notify(new);
            }
        }
        Err(why) => finish(shared, Err(why)),
    }
}

/// Stores what GitHub has sent. Returns what to tell, once for each version. The error is English.
fn keep(shared: &Shared, trust: &Trust, text: Vec<u8>) -> Result<Option<Notice>, String> {
    let (news, offer) = lang::english(|| {
        let judged = trust.judge(&text);
        judged.map_err(|why| tf!("What GitHub sent cannot be used. {why}", why = why))
    })?;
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
        // lang: max 255
        Ok(()) => t!("Open Task Control and click \"Update now\"."),
        Err(_) => t!("It has to be installed by hand. Task Control says where to get it."),
    };

    Ok(Some(Notice::Say {
        title: tf!(
            "Task Control {version} is available",
            version = news.version
        ), // lang: max 63
        text: what.into(),
        warning: false,
    }))
}

#[cfg(test)]
pub(crate) mod tests;
