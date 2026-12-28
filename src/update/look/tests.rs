use std::cell::{Cell, RefCell};
use std::io::Write;
use std::sync::Arc;

use super::*;
use crate::update::tests::{text, Book, Signer};
use crate::update::Key;

thread_local! {
    /// What `Trust::real` is for this thread. See `Case::pretend`.
    pub(crate) static PRETEND: Cell<Option<Trust<'static>>> = const { Cell::new(None) };
}

const NOW: i64 = 1_800_000_000;

/// A copy with updates switched on, its key, and a GitHub that answers as `says`.
pub(crate) struct Case {
    pub shared: Arc<Shared>,
    signer: Signer,
    book: Book,
    says: RefCell<Result<Vec<u8>, Failure>>,
    asked: Cell<u32>,
}

impl Case {
    fn new(test: &str) -> Case {
        let case = Case::of(Shared::new(None), test);
        switch(&case.shared, true);
        case
    }

    /// As it is before anybody has switched it on.
    pub fn of(shared: Arc<Shared>, test: &str) -> Case {
        Case {
            shared,
            signer: Signer::new(),
            book: Book::new(test),
            says: RefCell::new(Err(Failure::NoConnection)),
            asked: Cell::new(0),
        }
    }

    /// The program itself believes the key of this test, as long as this is there.
    pub fn pretend(&self) {
        let keys: &'static [Key] = Box::leak(Box::new([self.signer.public()]));
        let trust = self.book.trust(&[]);
        let book = Box::leak(trust.book.to_string().into_boxed_str());
        let root = trust.root;
        PRETEND.set(Some(Trust { keys, root, book }));
    }

    pub fn loads(&self, now: Progress) {
        let _ = claim(&self.shared, Now::Loading(now));
        if let Now::Loading(p) = &mut lock(&self.shared.update).now {
            *p = now;
        }
    }

    pub fn ends(&self, done: Result<(), String>) {
        finish(&self.shared, done);
    }

    /// GitHub has the place, and nothing in it.
    pub fn has_nothing(&self) {
        *self.says.borrow_mut() = Err(Failure::NotFound);
    }

    pub fn offline(&self) {
        *self.says.borrow_mut() = Err(Failure::NoConnection);
    }

    /// GitHub has this version from now on.
    pub fn has(&self, version: &str) {
        self.has_text(&text().replace("0.2.0", version));
    }

    /// `update.txt` of this version, as it is stored.
    pub fn signed(&self, version: &str) -> String {
        let signed = self.signer.sign(&text().replace("0.2.0", version));
        String::from_utf8(signed).unwrap()
    }

    pub fn has_text(&self, text: &str) {
        *self.says.borrow_mut() = Ok(self.signer.sign(text));
    }

    /// The loop comes by at this time. Returns how often the network was asked.
    pub fn at(&self, now: i64) -> u32 {
        self.during(now, &|| ())
    }

    fn during(&self, now: i64, meanwhile: &dyn Fn()) -> u32 {
        self.asked.set(0);
        let fetch = |wanted, max, out: &mut dyn Write| {
            assert_eq!((wanted, max), (Wanted::News, MAX_NEWS));
            self.asked.set(self.asked.get() + 1);
            assert_eq!(self.shown(), Shown::Looking);
            meanwhile();
            let said = self.says.borrow().clone()?;
            let done = out.flush().and_then(|()| out.write_all(&said));
            done.map_err(|_| Failure::NotWritten)
        };
        let keys = [self.signer.public()];
        look(&self.shared, &self.book.trust(&keys), &fetch, now);
        self.asked.get()
    }

    fn shown(&self) -> Shown {
        let keys = [self.signer.public()];
        shown_with(&self.shared, &self.book.trust(&keys), true)
    }

    /// The version that can be installed, and whether it is hidden.
    fn ready(&self) -> Option<(String, bool)> {
        match self.shown() {
            Shown::Ready { news, later } => Some((news.version.to_string(), later)),
            _ => None,
        }
    }

    fn failed(&self) -> Option<String> {
        match self.shown() {
            Shown::Failed { why, .. } => Some(why),
            _ => None,
        }
    }

    /// The tray messages since the last call.
    fn told(&self) -> Vec<String> {
        let title = |notice| match notice {
            Notice::Say { title, .. } => title,
            other => panic!("{other:?}"),
        };
        let mut all = lock(&self.shared.notices);
        all.drain(..).map(title).collect()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        PRETEND.set(None);
    }
}

fn ready(version: &str) -> Option<(String, bool)> {
    Some((version.into(), false))
}

#[test]
fn off_means_that_nobody_is_asked() {
    let case = Case::new("off");
    case.has("900.0.0");
    for value in [None, Some("0"), Some(""), Some("yes")] {
        lock(&case.shared.settings).remove(ON);
        if let Some(value) = value {
            set(&case.shared, ON, value.into());
        }
        assert_eq!((case.at(NOW), case.shown()), (0, Shown::Off), "{value:?}");
    }
    // Switched off while it looks: what comes is not wanted any more.
    switch(&case.shared, true);
    assert_eq!(case.during(NOW, &|| switch(&case.shared, false)), 1);
    assert_eq!(case.shown(), Shown::Off);
    switch(&case.shared, true);
    assert_eq!(case.shown(), Shown::Looking);
    assert!(case.told().is_empty() && case.book.seen().is_none());
}

/// "Check now", with updates off and on.
#[test]
fn a_look_that_is_asked_for_is_one_look() {
    let case = Case::new("asked");
    let shared = &case.shared;
    let wakes = || shared.wait_look(Duration::ZERO) == Some(true);
    switch(shared, false);
    case.has("0.0.1");
    wakes();
    check(shared);
    assert!(wakes() && !is_on(shared));
    assert_eq!(case.shown(), Shown::Looking, "at once");
    check(shared);
    assert!(!wakes(), "no second one");
    let mut again = 0;
    let during = || {
        check(shared);
        assert!(!wakes(), "not while one runs either");
    };
    again += case.during(NOW, &during);
    assert_eq!((again, case.shown()), (1, Shown::NothingNew));
    // It stays off, and nothing is asked by itself, not even much later.
    assert_eq!(case.at(NOW + 9 * DAY), 0);
    assert!(!is_on(shared));

    // What is found stays, also after a restart, until the switch is used.
    case.has("900.0.0");
    check(shared);
    assert_eq!(case.at(NOW + 9 * DAY), 1);
    lock(&shared.update).now = Now::Idle;
    assert_eq!(case.ready(), ready("900.0.0"));
    assert!(case.shown().is_new());
    switch(shared, false);
    assert_eq!(case.shown(), Shown::Off);

    // Switched off before it began, and in the middle: nobody is asked, or nobody wants to know.
    check(shared);
    switch(shared, false);
    assert_eq!((case.at(NOW), case.shown()), (0, Shown::Off));
    check(shared);
    assert_eq!(case.during(NOW, &|| switch(shared, false)), 1);
    assert_eq!(case.shown(), Shown::Off);

    // Without a connection it says so, and never that it goes on looking.
    let new = Case::of(Shared::new(None), "asked-new");
    check(&new.shared);
    assert_eq!(new.at(NOW), 1);
    assert_eq!(new.failed(), Some(reason(Failure::NoConnection)));
    assert_eq!(new.at(NOW + 3600), 0);
    lock(&new.shared.update).now = Now::Idle;
    assert_eq!(new.shown(), Shown::Off);

    // Switched on: at any time, and the next look by itself is a day later.
    switch(shared, true);
    assert_eq!(case.at(NOW), 1);
    check(shared);
    assert_eq!(case.at(NOW + 60), 1);
    assert_eq!(case.at(NOW + DAY), 0);
    assert_eq!(case.at(NOW + DAY + 60), 1);
}

/// The installer has closed the copy that said so, and put it back.
#[test]
fn an_installation_that_did_not_finish_is_told() {
    let case = Case::new("back");
    case.has("900.0.0");
    assert_eq!(case.at(NOW), 1);
    set(&case.shared, TRIED, "900.0.0".into());
    let why = "The installation did not finish. Task Control is as it was before.";
    assert_eq!(case.failed(), Some(why.into()));
    assert!(case.shown().is_new() && arrived(&case.shared).is_none());
    // It stays until the user has seen to it.
    assert_eq!(case.failed(), Some(why.into()));
    forget_failure(&case.shared);
    assert_eq!(case.ready(), ready("900.0.0"));
    // A later version is another matter.
    set(&case.shared, TRIED, "899.0.0".into());
    assert_eq!(case.ready(), ready("900.0.0"));
}

#[test]
fn nothing_published_yet_is_no_failure() {
    let case = Case::new("nothing");
    case.has_nothing();
    assert_eq!(case.at(NOW), 1);
    let calm = Some("No new version is published.".to_string());
    assert_eq!(case.failed(), calm);
    assert_eq!(case.at(NOW + 3600), 0, "not again before tomorrow");
    lock(&case.shared.update).now = Now::Idle;
    assert_eq!(case.failed(), calm, "after a restart");
    lang::within(lang::Lang::German, || assert_ne!(case.failed(), calm));
    assert!(case.told().is_empty());
}

#[test]
fn it_looks_once_a_day() {
    let case = Case::new("day");
    assert_eq!(case.shown(), Shown::Looking, "before the first look");
    case.has("0.0.1");
    assert_eq!((case.at(NOW), case.shown()), (1, Shown::NothingNew));
    for hour in 1..24 {
        assert_eq!(case.at(NOW + hour * 3600), 0, "hour {hour}");
    }
    assert_eq!(case.at(NOW + DAY), 1);
    // The clock was years ahead and is right again.
    assert_eq!(case.at(NOW + 1000 * DAY), 1);
    assert_eq!(case.at(NOW + DAY + 60), 1);
    assert_eq!(case.at(NOW + DAY + 120), 0);
    // Switched on again: at once, and the thread that waits is woken.
    switch(&case.shared, false);
    let _ = case.shared.wait_look(Duration::ZERO);
    switch(&case.shared, true);
    assert_eq!(case.shared.wait_look(Duration::ZERO), Some(true));
    assert_eq!(case.at(NOW + DAY + 180), 1);
    assert!(case.told().is_empty());
}

/// Without a word of it, Settings would say after a restart that this version is the newest.
#[test]
fn a_look_that_failed_is_known_after_a_restart() {
    let case = Case::new("restart");
    let restart = || lock(&case.shared.update).now = Now::Idle;
    case.has_text("nonsense");
    case.at(NOW);
    let failed = case.shown();
    assert!(matches!(failed, Shown::Failed { news: None, .. }));
    restart();
    assert_eq!(case.shown(), failed);
    case.has("0.0.1");
    case.at(NOW + DAY);
    restart();
    assert_eq!(case.shown(), Shown::NothingNew);
}

#[test]
fn only_without_a_connection_it_tries_again_soon() {
    let case = Case::new("offline");
    for hour in 0..3 {
        assert_eq!(case.at(NOW + hour * 3600), 1);
        assert_eq!(case.failed(), Some(reason(Failure::NoConnection)));
    }
    *case.says.borrow_mut() = Err(Failure::BadAnswer);
    assert_eq!(case.at(NOW + 4 * 3600), 1);
    assert_eq!(case.failed(), Some(reason(Failure::BadAnswer)));
    assert_eq!(case.at(NOW + 5 * 3600), 0);
    // Not signed by us.
    let theirs = Signer::new().sign(&text().replace("0.2.0", "900.0.0"));
    *case.says.borrow_mut() = Ok(theirs);
    assert_eq!(case.at(NOW + 2 * DAY), 1);
    assert!(case.failed().unwrap().contains("not signed"));
    // None of this is worth a message, and a good look ends it.
    assert!(case.told().is_empty());
    case.has("900.0.0");
    assert_eq!(case.at(NOW + 4 * DAY), 1);
    assert_eq!(case.ready(), ready("900.0.0"));
}

#[test]
fn each_new_version_is_told_once() {
    let case = Case::new("told");
    case.has("900.0.0");
    case.at(NOW);
    assert_eq!(case.ready(), ready("900.0.0"));
    assert_eq!(case.told(), ["Task Control 900.0.0 is available"]);
    case.at(NOW + DAY);
    assert!(case.told().is_empty());
    // "Later" is for this version only.
    let keys = [case.signer.public()];
    hide(&case.shared, &case.book.trust(&keys));
    assert_eq!(case.ready(), Some(("900.0.0".into(), true)));
    case.has("900.1.0");
    case.at(NOW + 2 * DAY);
    assert_eq!(case.ready(), ready("900.1.0"));
    assert_eq!(case.told(), ["Task Control 900.1.0 is available"]);
    // The old file again: what was found stays.
    case.has("900.0.0");
    case.at(NOW + 3 * DAY);
    assert_eq!(case.ready(), ready("900.1.0"));
    // One that cannot take over our history.
    case.has_text(
        &text()
            .replace("0.2.0", "901.0.0")
            .replace("min_schema 5", "min_schema 900"),
    );
    case.at(NOW + 4 * DAY);
    assert!(
        matches!(case.shown(), Shown::ByHand { news, later: false } if news.version.to_string() == "901.0.0")
    );
    assert_eq!(case.told(), ["Task Control 901.0.0 is available"]);
    hide(&case.shared, &case.book.trust(&keys));
    assert!(matches!(case.shown(), Shown::ByHand { later: true, .. }));
}

/// What was found can still be installed, so that is what counts.
#[test]
fn a_failed_look_hides_nothing_that_was_found() {
    let case = Case::new("found");
    case.has("900.0.0");
    case.at(NOW);
    case.offline();
    assert_eq!(case.at(NOW + DAY), 1);
    assert_eq!(case.ready(), ready("900.0.0"));
}

#[test]
fn off_cancels_and_later_puts_a_failure_away() {
    let case = Case::new("cancels");
    case.has("900.0.0");
    case.at(NOW);
    let progress = Progress {
        done: 1,
        total: 2,
        last: false,
    };
    case.loads(progress);
    switch(&case.shared, false);
    assert!(lock(&case.shared.update).cancel);
    case.ends(Err("cancelled".into()));
    assert_eq!(case.shown(), Shown::Off);

    switch(&case.shared, true);
    case.loads(progress);
    case.ends(Err("why".into()));
    assert_eq!(case.failed(), Some("why".into()));
    let keys = [case.signer.public()];
    hide(&case.shared, &case.book.trust(&keys));
    assert_eq!(case.ready(), Some(("900.0.0".into(), true)));
}

#[test]
fn settings_see_what_goes_on() {
    let case = Case::new("shown");
    let keys = [case.signer.public()];
    let trust = case.book.trust(&keys);
    let not = shown_with(&case.shared, &trust, false);
    assert_eq!(not, Shown::NotInstalled);
    case.has("900.0.0");
    case.at(NOW);
    let progress = Progress {
        done: 1,
        total: 2,
        last: false,
    };
    claim(&case.shared, Now::Loading(progress)).unwrap();
    assert_eq!(case.shown(), Shown::Downloading(progress));
    // One at a time.
    assert_eq!(case.at(NOW + 9 * DAY), 0);
    finish(&case.shared, Err("why".into()));
    let Shown::Failed {
        why,
        news: Some(news),
    } = case.shown()
    else {
        panic!("{:?}", case.shown());
    };
    assert_eq!((why.as_str(), news.size), ("why", 4711));
    // Changed on the disk: it is not believed.
    let stored = setting(&case.shared, NEWS).unwrap();
    let changed = stored.replace("size 4711", "size 4712");
    set(&case.shared, NEWS, changed);
    assert!(matches!(case.shown(), Shown::Failed { news: None, .. }));
    // The program ends in the middle of a look: the next start looks again.
    switch(&case.shared, true);
    assert_eq!(case.during(NOW, &|| case.shared.end()), 1);
    assert_eq!(looked(&case.shared), None);
}

/// As long as there is no key, nothing of this is there.
#[test]
fn without_a_key_there_is_nothing_to_see() {
    if crate::update::KEYS.is_empty() {
        let shared = Shared::new(None);
        switch(&shared, true);
        assert_eq!(shown(&shared), None);
        daily(&shared);
        later(&shared);
        assert_eq!(looked(&shared), None);
        assert!(lock(&shared.notices).is_empty());
    }
}
