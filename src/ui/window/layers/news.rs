//! Updates as the whole window tells of them: the strip above the page, the mark in the rail, and the
//! About card.

use std::sync::mpsc::{Receiver, Sender};

use super::offer::id;
use super::*;
use crate::steady::Cause;
use crate::ui::actions::COPIED;
use crate::ui::cost::unix_now;
use crate::ui::settings::{AWAY, COPY, GO, LOOK, WHAT};
use crate::uninstall::{App, Flow, How, Origin, Step};
use crate::update::load::tests::{news, pretend_update};
use crate::update::look::tests::Case;
use crate::update::tests::text;
use crate::update::{is_on, later, BASE};

const NAME: &str = "Settings, a new version is ready";

/// The installed copy with the real Settings, and what stands in for GitHub.
fn begin(test: &str) -> (Bench, Case, Receiver<WriterMsg>) {
    begin_in(test, MINIMUM)
}

fn begin_in(test: &str, size: (f32, f32)) -> (Bench, Case, Receiver<WriterMsg>) {
    let (mut b, rx) = settings_in(size, 1.0);
    let case = Case::of(b.win.shared.clone(), test);
    case.pretend();
    changed(&mut b);
    (b, case, rx)
}

/// The message that comes after each change.
fn changed(b: &mut Bench) {
    b.win.handle(WM_SETTINGS, WPARAM(0), LPARAM(0));
    b.draw();
}

/// Version 900.0.0, which is this file, is found by a look.
fn found(b: &mut Bench, case: &Case, file: &[u8], min_schema: i64) {
    let news = news(file);
    let hash: String = news.sha256.iter().map(|b| format!("{b:02x}")).collect();
    case.has_text(&format!(
        "Task Control update 1\nversion 900.0.0\nsize {}\nsha256 {hash}\nmin_schema {min_schema}\n",
        news.size
    ));
    update::check(&b.win.shared);
    assert_eq!(case.at(unix_now()), 1);
    changed(b);
}

/// What the strip says, and its buttons.
fn strip(b: &Bench) -> (String, Vec<String>) {
    let all = b.win.ui.widgets.iter();
    let mine: Vec<&Widget> = all
        .filter(|w| (id(LOOK)..id(LOOK) + 16).contains(&w.id))
        .collect();
    let of = |role| mine.iter().filter(move |w| w.role == role);
    let words: Vec<&str> = of(Role::Text).map(|w| w.name.as_str()).collect();
    (
        words.join(". "),
        of(Role::Button).map(|w| w.name.clone()).collect(),
    )
}

/// Where the page begins.
fn page_top(b: &Bench) -> f32 {
    let of_page = |w: &&Widget| owner(w.id) == Some(Page::Monitor.owner());
    let all = b.win.ui.widgets.iter().filter(of_page);
    all.map(|w| w.rect.y).fold(f32::MAX, f32::min)
}

/// Waits for the thread of the update.
fn until(b: &mut Bench, what: &str, holds: impl Fn(&Bench) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        changed(b);
        if holds(b) {
            return;
        }
        assert!(Instant::now() < end, "{what}: {:?}", strip(b));
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Clicks on "Update now". Other tests save dumps and move data meanwhile, which stops it.
fn update_now(b: &mut Bench, button: u32) {
    let end = Instant::now() + Duration::from_secs(20);
    b.click_on(button);
    while !matches!(b.win.update.shown, Some(Shown::Downloading(_))) {
        assert!(Instant::now() < end, "{:?}", strip(b));
        std::thread::sleep(Duration::from_millis(20));
        b.click_on(button);
    }
}

fn downloading(test: &str, done: std::result::Result<(), String>) -> (Vec<u8>, Sender<()>) {
    let file: Vec<u8> = (0..40_000u32).map(|i| ((i * i) >> 5) as u8).collect();
    let (go, wait) = channel();
    pretend_update(test, file.clone(), wait, done);
    (file, go)
}

const READY: &str = "Version 900.0.0 is ready. Task Control restarts once, your history stays.";

fn cog(b: &Bench) -> String {
    b.win.ui.get(COG).unwrap().name.clone()
}

fn says(b: &Bench) -> String {
    b.win.ui.get(UPDATE_TEXT).unwrap().name.clone()
}

#[test]
fn settings_has_a_mark_while_a_version_is_offered() {
    let (mut b, case, _rx) = begin("mark");
    assert_eq!(cog(&b), "Settings");
    case.has("0.0.1");
    update::switch(&b.win.shared, true);
    assert_eq!(case.at(unix_now()), 1);
    changed(&mut b);
    assert_eq!(cog(&b), "Settings", "nothing new");
    case.has("900.0.0");
    update::check(&b.win.shared);
    assert_eq!(case.at(unix_now()), 1);
    changed(&mut b);
    assert_eq!(cog(&b), NAME);
    later(&b.win.shared);
    changed(&mut b);
    assert_eq!(cog(&b), "Settings", "put off");
}

#[test]
fn about_checks_and_says_what_it_found() {
    let (mut b, case, _rx) = begin("about");
    b.win.run(ABOUT);
    b.draw();
    assert!(says(&b).starts_with("GitHub sees your internet address"));
    b.focus(CHECK);
    b.key(VK_RETURN);
    assert_eq!(says(&b), "Looking for a new version\u{2026}");
    let button = b.win.ui.get(CHECK).unwrap();
    assert!(!button.enabled && button.name == "Check now");

    case.has("0.0.1");
    assert_eq!(case.at(unix_now()), 1);
    changed(&mut b);
    let newest = format!(
        "Task Control {} is the newest. Looked today, ",
        env!("CARGO_PKG_VERSION")
    );
    assert!(says(&b).starts_with(&newest), "{}", says(&b));
    assert!(!is_on(&b.win.shared), "only this once");

    case.offline();
    b.click_on(CHECK);
    assert_eq!(case.at(unix_now()), 1);
    changed(&mut b);
    assert!(says(&b).starts_with("GitHub cannot be reached."));

    case.has("900.0.0");
    b.click_on(CHECK);
    assert_eq!(case.at(unix_now()), 1);
    changed(&mut b);
    assert_eq!(says(&b), READY);
    // The same button does it, also with the keyboard still on it.
    assert_eq!(b.win.ui.get(CHECK).unwrap().name, "Update now");

    // Not installed: how to get them, and nothing to click in vain.
    b.win.update.shown = Some(Shown::NotInstalled);
    b.win.dirty = true;
    b.draw();
    assert_eq!(says(&b), "Install Task Control to get updates.");
    assert!(b.win.ui.get(CHECK).is_none());
}

/// One click, and all the rest goes by itself, in the same place.
#[test]
fn one_click_in_the_strip_updates() {
    for size in [MINIMUM, DEFAULT] {
        let why = "Task Control was not installed. The disk is full.";
        let (mut b, case, _rx) = begin_in("strip", size);
        let page = page_top(&b);
        assert_eq!(strip(&b), (String::new(), vec![]));
        let (file, go) = downloading("strip", Err(why.into()));
        found(&mut b, &case, &file, 5);
        let ready = (READY.to_string(), vec!["Update now".into(), "Later".into()]);
        assert_eq!(strip(&b), ready);
        let now = page_top(&b);
        assert_eq!(now, page + b.win.update.top);
        assert!(b.win.update.top >= 52.0);
        // Nothing has begun by itself.
        assert!(!matches!(b.win.update.shown, Some(Shown::Downloading(_))));

        update_now(&mut b, id(GO));
        assert!(
            b.win.dialogs.is_empty() && b.open().is_none(),
            "no question"
        );
        until(&mut b, "half", |b| strip(b).0.contains("20 KB of 39 KB"));
        let (words, buttons) = strip(&b);
        assert!(
            words.starts_with("Downloading the new version. "),
            "{words}"
        );
        assert_eq!(buttons, ["Cancel"]);
        let bar = b.win.ui.widgets.iter().find(|w| w.name == "Downloaded");
        assert_eq!(bar.unwrap().value, "50 %");
        go.send(()).unwrap();
        go.send(()).unwrap();
        until(&mut b, "installing", |b| strip(b).1.is_empty());
        let last = "Installing the new version. Task Control closes in a moment and opens again.";
        assert_eq!(strip(&b).0, last);

        // It did not work: the reason, and once more, which can be cancelled.
        go.send(()).unwrap();
        until(&mut b, "failed", |b| strip(b).0.contains("not installed"));
        let (words, buttons) = strip(&b);
        assert_eq!(words, format!("Version 900.0.0 was not installed. {why}"));
        assert_eq!(buttons, ["Try again", "Later"]);
        let (_, go) = downloading("strip-again", Ok(()));
        update_now(&mut b, id(GO));
        b.click_on(id(AWAY));
        go.send(()).unwrap();
        until(&mut b, "cancelled", |b| strip(b) == ready);

        // To the end. This copy is still here only as the installer is none.
        let (_, go) = downloading("strip-end", Ok(()));
        b.focus(id(GO));
        update_now(&mut b, id(GO));
        (0..3).for_each(|_| go.send(()).unwrap());
        until(&mut b, "done", |b| strip(b).1.len() == 2);
        let tried = lock(&b.win.shared.settings).get("updates_tried").cloned();
        assert_eq!(tried.as_deref(), Some("900.0.0"));
    }
}

#[test]
fn the_keyboard_stays_in_the_strip() {
    let (mut b, case, _rx) = begin("strip-keys");
    let (file, go) = downloading("strip-keys", Ok(()));
    found(&mut b, &case, &file, 5);
    b.focus(id(GO));
    let end = Instant::now() + Duration::from_secs(20);
    while b.win.ui.focus == Some(id(GO)) && Instant::now() < end {
        b.key(VK_RETURN);
    }
    assert_eq!(b.win.ui.focus, Some(id(AWAY)), "on Cancel");
    b.key(VK_RETURN);
    go.send(()).unwrap();
    until(&mut b, "cancelled", |b| strip(b).1.len() == 2);
    assert_eq!(b.win.ui.focus, Some(id(GO)));
    b.focus(id(AWAY));
    b.key(VK_RETURN);
    assert_eq!(strip(&b).0, "");
    assert!(b.win.ui.focused().is_some(), "in the page");
}

#[test]
fn the_strip_is_on_every_page_until_later_and_behind_an_overload() {
    let (mut b, case, _rx) = begin("pages");
    found(&mut b, &case, b"file", 5);
    for page in Page::ALL {
        b.win.go(page);
        b.draw();
        assert_eq!(strip(&b).0, READY, "{page:?}");
    }
    let shared = b.win.shared.clone();
    shared.steady.set(Some(Cause::Cpu));
    changed(&mut b);
    assert_eq!(strip(&b).0, READY, "Monitor has the other one");
    b.win.go(Page::Monitor);
    b.draw();
    assert_eq!((strip(&b).0.as_str(), b.win.update.top), ("", 0.0));
    shared.steady.set(None);
    changed(&mut b);
    assert_eq!(strip(&b).0, READY);
    b.click_on(id(AWAY));
    assert_eq!((strip(&b).0.as_str(), b.win.update.top), ("", 0.0));
    assert_eq!(cog(&b), "Settings");
}

/// What runs still stops it, and says so where the click was.
#[test]
fn an_uninstallation_stops_the_update_with_its_reason() {
    let (mut b, case, _rx) = begin("stopped");
    let (file, _go) = downloading("stopped", Ok(()));
    found(&mut b, &case, &file, 5);
    *lock(&b.win.shared.uninstall) = Some(Flow {
        app: App {
            id: "id".into(),
            origin: Origin::Machine,
            name: "App".into(),
            publisher: String::new(),
            version: String::new(),
            size: None,
            date: None,
            last_used: None,
            icon: None,
            folder: None,
            named: false,
            how: How::Missing,
        },
        step: Step::Preparing,
    });
    let why = "An app is being uninstalled. Finish that first, then try again.";
    b.click_on(id(GO));
    let (words, buttons) = strip(&b);
    assert_eq!(words, format!("Version 900.0.0 is ready. {why}"));
    assert_eq!(buttons, ["Try again", "Later"]);
    b.win.run(ABOUT);
    b.draw();
    assert!(says(&b).ends_with(why));
    assert_eq!(b.win.ui.get(CHECK).unwrap().name, "Try again");
}

#[test]
fn a_version_for_the_hand_has_no_update_now() {
    let (mut b, case, _rx) = begin("hand");
    found(&mut b, &case, b"file", 900);
    let (words, buttons) = strip(&b);
    assert!(words.starts_with("Version 900.0.0 has to be installed by hand. It cannot"));
    assert!(words.ends_with(BASE));
    assert_eq!(buttons, ["Copy address", "Later"]);
    b.click_on(id(COPY));
    assert_eq!(COPIED.take(), (BASE.into(), false));
    assert_eq!(strip(&b).1, ["Copied", "Later"]);
    b.win.run(ABOUT);
    b.draw();
    assert!(says(&b).ends_with(BASE));
    b.click_on(CHECK);
    assert_eq!(COPIED.take(), (BASE.into(), false));
}

#[test]
fn about_updates_at_one_click() {
    let (mut b, case, _rx) = begin("about-update");
    let (file, go) = downloading("about-update", Ok(()));
    found(&mut b, &case, &file, 5);
    b.win.run(ABOUT);
    b.draw();
    let button = b.win.ui.get(CHECK).unwrap().rect;
    update_now(&mut b, CHECK);
    until(&mut b, "half", |b| says(b).contains("20 KB of 39 KB"));
    assert!(b.win.about, "it stays open");
    assert_eq!(b.win.ui.get(UPDATE_LOADED).unwrap().value, "50 %");
    let cancel = b.win.ui.get(CHECK).unwrap();
    assert_eq!(cancel.name, "Cancel");
    assert!(
        cancel.rect.y >= button.y + button.h,
        "not under a second click"
    );
    b.click_on(CHECK);
    go.send(()).unwrap();
    until(&mut b, "cancelled", |b| says(b) == READY);
}

#[test]
fn the_new_version_says_once_that_it_is_there() {
    let (mut b, case, _rx) = begin("arrived");
    let ours = env!("CARGO_PKG_VERSION");
    let set = |b: &Bench, key: &str, value: &str| {
        lock(&b.win.shared.settings).insert(key.into(), value.into());
    };
    // It is an older one that is back.
    set(&b, "updates_tried", "900.0.0");
    changed(&mut b);
    assert_eq!(strip(&b).0, "");
    set(&b, "updates_tried", ours);
    changed(&mut b);
    let now = format!("Task Control is now version {ours}.");
    assert_eq!(strip(&b), (now.clone(), vec!["Close".into()]));
    changed(&mut b);
    assert_eq!(strip(&b).0, now, "until it is closed");
    b.click_on(id(AWAY));
    changed(&mut b);
    assert_eq!(strip(&b).0, "");

    // With what is new, as it was signed.
    case.has(ours);
    update::check(&b.win.shared);
    case.at(unix_now());
    let signed = case.signed(ours);
    set(&b, "update_news", &signed);
    set(&b, "updates_tried", ours);
    changed(&mut b);
    assert_eq!(strip(&b).1, ["What is new", "Close"]);
    b.click_on(id(WHAT));
    let dialog = b.win.dialogs.front().unwrap();
    let lines = "\u{2022} Updates by themselves\n\u{2022} A second line";
    assert_eq!(
        (dialog.title.as_str(), dialog.text.as_str()),
        ("What is new", lines)
    );
    b.key(VK_ESCAPE);
    assert_eq!(strip(&b).0, now);
    let again = Window::new(b.win.shared.clone(), Make::all(), Some(96));
    assert!(again.update.top == 0.0 && update::arrived(&b.win.shared).is_none());
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn updates_in_the_window_visual() {
    for (look, mode) in [("dark", Mode::Dark), ("light", Mode::Light)] {
        for (name, size) in [("", DEFAULT), ("small-", MINIMUM)] {
            let shared = crate::ui::gallery::desk(true);
            let (tx, _rx) = channel();
            let _ = shared.writer.set(tx);
            let case = Case::of(shared.clone(), "window-visual");
            case.pretend();
            let mut win = Window::new(shared.clone(), Make::all(), Some(96));
            win.mode = mode;
            (win.active, win.glass, win.clear) = (true, true, true);
            win.theme = theme::resolve(mode, Accent::Teal).on_glass();
            let (w, h) = (size.0 as u32, size.1 as u32);
            let mut g = Gfx::offscreen_clear(w, h, 96.0).expect("gfx");
            let desktop = testutil::desktop(w as usize, h as usize, win.theme.dark);
            let mut save = |win: &mut Window, what: &str| {
                for _ in 0..3 {
                    win.dirty = true;
                    win.draw(&mut g, size, false);
                    assert!(!g.end());
                    win.tell_focus();
                }
                g.lay_over(&desktop);
                g.save_bmp(&out_dir().join(format!("news-{look}-{name}{what}.bmp")));
            };
            win.about = true;
            save(&mut win, "about-off");
            win.run(CHECK);
            save(&mut win, "about-looking");
            for (what, answer) in [
                ("newest", Some("0.0.1")),
                ("none", None),
                ("bad", Some("nonsense")),
                ("ready", Some("900.0.0")),
            ] {
                match answer {
                    Some("nonsense") => case.has_text("nonsense"),
                    Some(version) => case.has(version),
                    None => case.has_nothing(),
                }
                update::check(&shared);
                case.at(unix_now());
                win.read_update();
                save(&mut win, &format!("about-{what}"));
            }
            // Half of it, the installer, a failure, and what waits in Alerts at the same time.
            let progress = |last| crate::place::Progress {
                done: 4_980_736,
                total: 9_961_472,
                last,
            };
            for about in [true, false] {
                win.about = about;
                let mut save = |win: &mut Window, what: &str| {
                    win.read_update();
                    save(
                        win,
                        &format!("{}-{what}", if about { "about" } else { "strip" }),
                    );
                };
                save(&mut win, "update");
                case.loads(progress(false));
                save(&mut win, "progress");
                case.loads(progress(true));
                save(&mut win, "last");
                case.ends(Err("Nothing was changed. What came is not the file that we have signed, so it was deleted.".into()));
                save(&mut win, "failed");
                case.loads(progress(false));
                case.ends(Ok(()));
            }
            win.read_update();
            shared.steady.set(Some(Cause::Memory));
            save(&mut win, "strip-overload");
            shared.steady.set(None);
            save(&mut win, "rail");
            for page in [Page::Apps, Page::System, Page::Events, Page::Notifications] {
                win.go(page);
                save(&mut win, &format!("strip-{page:?}"));
            }
            win.go(Page::Monitor);
            win.open_panel(Panel::Settings);
            win.slide.set(1.0);
            save(&mut win, "start");
            win.close_panel(false);
            win.about = true;
            for (what, shown) in [
                ("uninstalled", Shown::NotInstalled),
                (
                    "place",
                    Shown::Failed {
                        why: tf!(
                            "GitHub sends downloads from a new place. Get this version by hand: {address}",
                            address = BASE
                        ),
                        news: None,
                    },
                ),
            ] {
                win.update.shown = Some(shown);
                save(&mut win, &format!("about-{what}"));
            }
            win.about = false;
            win.update.shown = None;
            let set = |key: &str, value: String| {
                lock(&shared.settings).insert(key.into(), value);
            };
            set("update_news", case.signed(env!("CARGO_PKG_VERSION")));
            set("updates_tried", env!("CARGO_PKG_VERSION").into());
            win.read_update();
            save(&mut win, "strip-arrived");
            win.run(id(WHAT));
            save(&mut win, "strip-new");
            win.run(DISMISS);
            case.has_text(
                &text()
                    .replace("0.2.0", "900.0.0")
                    .replace("schema 5", "schema 900"),
            );
            update::check(&shared);
            case.at(unix_now());
            win.read_update();
            save(&mut win, "strip-hand");
        }
    }
}
