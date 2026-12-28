//! Updates: every state as the program itself comes to it, with a key made for the test.

use super::*;
use crate::ui::actions::COPIED;
use crate::ui::gallery::{frame_with, Front, DEFAULT, SMALLEST};
use crate::ui::monitor::Monitor;
use crate::ui::screens::Page;
use crate::ui::settings::update::*;
use crate::update::look::tests::Case;
use crate::update::BASE;

const GITHUB: &str = "GitHub sees your internet address, nothing else.";

/// `update.txt` of 900.0.0 with these lines about what is new.
fn news(min_schema: i64, new: &[&str]) -> String {
    let new: String = new.iter().map(|l| format!("new {l}\n")).collect();
    let hash = "0f".repeat(32);
    format!(
        "Task Control update 1\nversion 900.0.0\nsize 9961472\nsha256 {hash}\n\
         min_schema {min_schema}\n{new}"
    )
}

/// The panel in the installed copy, and what stands in for GitHub. Off, as it is at first.
fn begin(test: &str) -> (Settings, Case, Receiver<WriterMsg>) {
    let (mut p, rx) = lively(true);
    let case = Case::of(p.shared.clone(), test);
    case.pretend();
    p.on_event(&Event::QueryDone);
    assert_eq!(p.update, Some(Shown::Off));
    (p, case, rx)
}

/// The same with a version that was found.
fn offered(test: &str, text: &str) -> (Settings, Case, Receiver<WriterMsg>) {
    let (mut p, case, rx) = begin(test);
    press_on(&mut p, SET_DAILY);
    case.has_text(text);
    look(&mut p, &case);
    (p, case, rx)
}

fn look(p: &mut Settings, case: &Case) {
    // So that it is due.
    set(p, "updates_last", "");
    assert_eq!(case.at(cost::unix_now()), 1);
    p.on_event(&Event::QueryDone);
}

fn id(part: u32) -> u32 {
    Row::Updates.id(part)
}

fn press_on(p: &mut Settings, part: u32) {
    p.on_event(&Event::Action(id(part)));
}

fn says(p: &Settings) -> String {
    p.words(Row::Updates, &light()).2
}

/// The names of what is there of the updates, on the page that is open.
fn seen(p: &mut Settings) -> Vec<(u32, String)> {
    let ui = draw(p, &light());
    let mine = |w: &&Widget| (id(0)..id(0x10)).contains(&w.id);
    let all = ui.widgets.iter().filter(mine);
    all.map(|w| (w.id - id(0), w.name.clone())).collect()
}

fn buttons(p: &mut Settings) -> Vec<String> {
    let all = seen(p).into_iter();
    let all = all.filter(|w| [GO, COPY, WHAT, AWAY, LOOK].contains(&w.0));
    all.map(|w| w.1).collect()
}

fn has(p: &mut Settings, part: u32) -> Option<String> {
    seen(p).into_iter().find(|w| w.0 == part).map(|w| w.1)
}

#[test]
fn without_a_key_nothing_is_there() {
    let (mut p, _rx) = lively(true);
    p.read_update();
    p.on_event(&Event::QueryDone);
    let t = light();
    if crate::update::KEYS.is_empty() {
        assert_eq!(p.update, None);
        assert!(seen(&mut p).is_empty());
        p.open_topic(Topic::Start, FIND);
        assert!(seen(&mut p).is_empty());
        assert_eq!(p.found("update", &t), [Row::About]);
    }
}

#[test]
fn the_row_says_how_it_is() {
    let (mut p, case, _rx) = begin("row");
    p.open_topic(Topic::Start, FIND);
    assert_eq!(p.control(Row::Updates), Control::Choice("Off"));
    let off = format!("Off. Only \"Check now\" asks GitHub.\n{GITHUB}");
    assert_eq!(says(&p), off);
    assert_eq!(buttons(&mut p), ["Check now"]);
    assert_eq!(has(&mut p, 0).unwrap(), "Look for updates, Off");

    // The menu, and what it does.
    press_on(&mut p, 0);
    let Some(Cmd::Menu(menu)) = p.commands().pop() else {
        panic!("no menu");
    };
    assert!(menu.owner == id(0) && menu.anchor.w > 40.0 && menu.items.len() == 2);
    press_on(&mut p, SET_OFF);
    assert_eq!(p.setting("updates"), "", "as it is already");
    press_on(&mut p, SET_DAILY);
    assert_eq!(p.setting("updates"), "1");
    assert_eq!(p.control(Row::Updates), Control::Choice("Once a day"));
    assert_eq!(
        says(&p),
        format!("Looking for a new version\u{2026}\n{GITHUB}")
    );

    case.offline();
    look(&mut p, &case);
    let offline = "GitHub cannot be reached. Is this PC connected to the internet?";
    assert_eq!(says(&p), format!("{offline}\n{GITHUB}"));
    assert_eq!(buttons(&mut p), ["Check now"], "no warning");
    assert_eq!(has(&mut p, HEAD), None);

    case.has("0.0.1");
    look(&mut p, &case);
    let ours = env!("CARGO_PKG_VERSION");
    let newest = format!("Task Control {ours} is the newest. Looked today, ");
    assert!(says(&p).starts_with(&newest), "{}", says(&p));
    assert!(says(&p).ends_with(&format!(".\n{GITHUB}")));
    // Once more is not another look.
    let before = p.setting("updates_last");
    press_on(&mut p, SET_DAILY);
    assert_eq!(p.setting("updates_last"), before);

    press_on(&mut p, SET_OFF);
    assert_eq!(p.setting("updates"), "0");
    assert_eq!(says(&p), off);

    // Not installed: the way that is there already.
    let (mut p, _rx) = lively(false);
    p.update = Some(Shown::NotInstalled);
    assert_eq!(says(&p), "Install Task Control to get updates.");
    p.open_topic(Topic::Start, FIND);
    assert!(buttons(&mut p).is_empty());
    assert_eq!(p.control(Row::Updates), p.control(Row::Start));
    p.on_event(&Event::Action(id(0)));
    let Some(Cmd::Ask(d)) = p.commands().pop() else {
        panic!("does not ask");
    };
    assert_eq!(d.title, "Install Task Control?");
}

#[test]
fn check_now_looks_once_while_updates_are_off() {
    let (mut p, case, _rx) = begin("check");
    p.open_topic(Topic::Start, FIND);
    p.on_event(&Event::Focus(Some(id(LOOK))));
    press_on(&mut p, LOOK);
    let looking = format!("Looking for a new version\u{2026}\n{GITHUB}");
    assert_eq!(says(&p), looking);
    let ui = draw(&mut p, &light());
    assert!(!ui.get(id(LOOK)).unwrap().enabled, "not twice");
    case.has_nothing();
    assert_eq!(case.at(cost::unix_now()), 1);
    p.on_event(&Event::QueryDone);
    let none = format!("No new version is published.\n{GITHUB}");
    assert_eq!(says(&p), none);

    press_on(&mut p, LOOK);
    case.has_text(&news(5, &[]));
    assert_eq!(case.at(cost::unix_now()), 1);
    p.on_event(&Event::QueryDone);
    assert_eq!(p.focus, Some(id(GO)), "the button is gone");
    assert_eq!(has(&mut p, HEAD).unwrap(), "Version 900.0.0 is ready");
    assert_eq!(buttons(&mut p), ["Update now", "Later"]);
    // The daily look is as it was.
    assert_eq!(p.setting("updates"), "");
    assert_eq!(p.control(Row::Updates), Control::Choice("Off"));
}

#[test]
fn the_start_page_says_the_version() {
    let (mut p, _rx) = lively(true);
    let ui = draw(&mut p, &light());
    let version = ui.get(Row::About.id(TEXT)).unwrap();
    let ours = env!("CARGO_PKG_VERSION");
    assert_eq!(version.name, format!("Version {ours}"));
    let exit = ui.get(Row::Exit.id(TEXT)).unwrap().rect;
    assert!(version.rect.x + version.rect.w < exit.x);
}

#[test]
fn the_time_of_the_last_look_is_said() {
    let at = |s| fmt::parse_local(s).unwrap();
    let now = at("2026-12-28 15:00");
    for (looked, text) in [
        ("2026-12-28 14:02", "Looked today, 14:02."),
        ("2026-12-28 00:00", "Looked today, 00:00."),
        ("2026-12-27 23:59", "Looked yesterday, 23:59."),
        ("2026-12-26 23:59", "Looked on Dec 26 23:59."),
    ] {
        assert_eq!(when(at(looked), now), text);
    }
}

#[test]
fn a_new_version_has_a_card_until_later() {
    let (mut p, case, _rx) = offered("card", &news(5, &["First", "Second"]));
    for topic in [None, Some(Topic::Start)] {
        if let Some(topic) = topic {
            p.open_topic(topic, FIND);
        }
        assert_eq!(has(&mut p, HEAD).unwrap(), "Version 900.0.0 is ready");
        assert_eq!(
            has(&mut p, WORDS).unwrap(),
            "Task Control restarts once, your history stays."
        );
        assert_eq!(buttons(&mut p), ["Update now", "What is new", "Later"]);
    }
    assert!(says(&p).starts_with("Looked today, "));

    // What is new opens in place, and the reader hears whether it is open.
    p.back();
    assert_eq!(has(&mut p, LINES), None);
    let before = p.height();
    press_on(&mut p, WHAT);
    assert_eq!(has(&mut p, LINES).unwrap(), "First\nSecond");
    assert!(p.height() > before);
    let ui = draw(&mut p, &light());
    assert_eq!(ui.get(id(WHAT)).unwrap().expanded, Some(true));
    press_on(&mut p, WHAT);
    assert!(p.commands().is_empty() && has(&mut p, LINES).is_none());

    // Later: the start page is as before, and the row still has it.
    let pressed = Some(id(AWAY));
    p.on_event(&Event::Focus(pressed));
    press_on(&mut p, AWAY);
    assert_eq!(p.focus, Some(FIND));
    assert!(seen(&mut p).is_empty());
    p.open_topic(Topic::Start, FIND);
    let text = "Version 900.0.0 is ready. Task Control restarts once, your history stays.";
    assert_eq!(says(&p), format!("{text}\n{GITHUB}"));
    assert_eq!(buttons(&mut p), ["Update now", "What is new", "Check now"]);
    assert_eq!(has(&mut p, HEAD), None);

    // Only for that version.
    p.back();
    case.has_text(&news(5, &[]).replace("900.0.0", "900.1.0"));
    look(&mut p, &case);
    assert_eq!(has(&mut p, HEAD).unwrap(), "Version 900.1.0 is ready");
    assert_eq!(buttons(&mut p), ["Update now", "Later"]);
}

#[test]
fn a_version_for_the_hand_has_a_reason_and_an_address() {
    let (mut p, _case, _rx) = offered("hand", &news(900, &["First"]));
    assert_eq!(
        has(&mut p, HEAD).unwrap(),
        "Version 900.0.0 has to be installed by hand"
    );
    let text = has(&mut p, WORDS).unwrap();
    assert!(text.contains("cannot continue your history") && text.ends_with(BASE));
    assert_eq!(buttons(&mut p), ["Copy address", "What is new", "Later"]);
    press_on(&mut p, COPY);
    assert_eq!(COPIED.take(), (BASE.into(), false));
    assert_eq!(buttons(&mut p)[0], "Copied");
    press_on(&mut p, AWAY);
    assert!(seen(&mut p).is_empty());
    p.open_topic(Topic::Start, FIND);
    assert!(says(&p).contains(BASE));
    assert_eq!(
        buttons(&mut p),
        ["Copy address", "What is new", "Check now"]
    );
}

#[test]
fn a_download_is_seen_and_its_failure_too() {
    let (mut p, case, _rx) = offered("load", &news(5, &[]));
    // It cannot begin: in the test nothing is installed. What is said stands in the card.
    press_on(&mut p, GO);
    assert_eq!(has(&mut p, SAID).unwrap(), "Updates are off.");
    let mut now = place::Progress {
        done: 4_980_736,
        total: 9_961_472,
        last: false,
    };
    case.loads(now);
    p.on_event(&Event::QueryDone);
    assert_eq!(has(&mut p, HEAD).unwrap(), "Downloading the new version");
    assert_eq!(has(&mut p, WORDS).unwrap(), "4.8 MB of 9.5 MB");
    let ui = draw(&mut p, &light());
    assert_eq!(ui.get(id(LOADED)).unwrap().value, "50 %");
    assert_eq!(buttons(&mut p), ["Cancel"]);
    p.on_event(&Event::Focus(Some(id(AWAY))));
    press_on(&mut p, AWAY);
    case.ends(Err("cancelled".into()));
    p.on_event(&Event::QueryDone);
    // The keyboard goes on where it was, and all is as before.
    assert_eq!(p.focus, Some(id(GO)));
    assert_eq!(buttons(&mut p), ["Update now", "Later"]);

    case.loads(now);
    now.last = true;
    case.loads(now);
    p.on_event(&Event::QueryDone);
    assert_eq!(has(&mut p, HEAD).unwrap(), "Installing the new version");
    assert!(buttons(&mut p).is_empty(), "too late");

    let why = "Nothing was changed. The file could not be written to the disk.";
    case.ends(Err(why.into()));
    p.on_event(&Event::QueryDone);
    assert_eq!(
        has(&mut p, HEAD).unwrap(),
        "Version 900.0.0 was not installed"
    );
    assert_eq!(has(&mut p, WORDS).unwrap(), why);
    assert_eq!(buttons(&mut p), ["Try again", "Later"]);
    press_on(&mut p, AWAY);
    assert!(seen(&mut p).is_empty());
    // GitHub sends from a new place: there is an address to copy.
    case.loads(now);
    case.ends(Err(format!("Get this version by hand: {BASE}")));
    p.on_event(&Event::QueryDone);
    assert_eq!(buttons(&mut p), ["Copy address", "Try again", "Later"]);
}

/// Reading it checks a signature.
#[test]
fn it_is_read_only_after_a_change() {
    let (mut p, _case, _rx) = offered("read", &news(5, &[]));
    set(&p, "update_news", "not signed");
    draw(&mut p, &light());
    p.on_event(&Event::Tick);
    assert_eq!(has(&mut p, HEAD).unwrap(), "Version 900.0.0 is ready");
    assert!(p.on_event(&Event::QueryDone), "drawn again");
    assert!(!p.on_event(&Event::QueryDone), "not again");
    assert_eq!(p.update, Some(Shown::NothingNew));
}

#[test]
fn it_is_reached_by_words_and_keys() {
    let (mut p, _case, _rx) = offered("reach", &news(5, &["First"]));
    let t = light();
    for text in [
        "update",
        "updates",
        "new version",
        "version",
        "check",
        "check for updates",
        "offline",
        "internet",
        "github",
    ] {
        assert!(p.found(text, &t).contains(&Row::Updates), "{text}");
    }
    assert_eq!(p.found("update", &t)[0], Row::Updates);
    // From the search down to the card, along it, and on to the topics.
    draw(&mut p, &t);
    p.on_event(&Event::Focus(Some(FIND)));
    let mut go = |vk, to| {
        assert!(press(&mut p, vk));
        assert_eq!(p.focus, Some(to));
        p.on_event(&Event::Focus(Some(to)));
    };
    go(VK_DOWN, id(GO));
    go(VK_RIGHT, id(WHAT));
    go(VK_RIGHT, id(AWAY));
    go(VK_LEFT, id(WHAT));
    go(VK_UP, FIND);
}

/// With all of it the usual window still needs no scrolling, except for the card at the very end.
#[test]
fn the_card_fits_into_the_usual_window() {
    const ROOM: f32 = 959.0 - 44.0 - 60.0;
    let (mut p, _case, _rx) = offered("fits", &news(5, &["First"]));
    draw(&mut p, &light());
    let support = p.spots.iter().find(|s| s.0 == Row::Support).unwrap();
    assert!(support.1 < ROOM, "{support:?}");
    p.open_topic(Topic::Start, FIND);
    draw(&mut p, &light());
    assert!(p.height() < ROOM, "{}", p.height());
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn update_visual() {
    let lines = [
        "Games are found by themselves, also those that no store has installed.",
        "When a game stutters, Task Control says which app was to blame.",
        "Spanish and German.",
    ];
    let long: Vec<String> = (1..=24)
        .map(|n| format!("{n}. {}", lines[n % 3].repeat(1 + n % 2)))
        .collect();
    let long: Vec<&str> = long.iter().map(String::as_str).collect();
    let progress = |last| place::Progress {
        done: 4_980_736,
        total: 9_961_472,
        last,
    };
    let dark = resolve(Mode::Dark, Accent::Teal);
    for (name, t) in [("dark", dark), ("light", light()), ("contrast", contrast())] {
        for (size, window, zoom) in [
            ("", DEFAULT, 100),
            ("small-", SMALLEST, 100),
            ("150-", SMALLEST, 150),
        ] {
            // The start page and the topic, each in the whole window.
            let save = |what: &str, p: Settings, front: Front| {
                let shared = p.shared.clone();
                let mut page = Monitor::new(shared);
                let mut panel: Box<dyn Screen> = Box::new(p);
                panel.on_event(&Event::QueryDone);
                let name = format!("update-{name}-{size}{what}");
                frame_with(
                    &name,
                    Page::Monitor,
                    &mut page,
                    Some(&mut panel),
                    window,
                    zoom,
                    &t,
                    front,
                );
            };
            let topic = |p: &mut Settings| {
                p.open_topic(Topic::Start, FIND);
                p.turn.set(1.0);
            };
            let both = |what: &str, make: &dyn Fn() -> (Settings, Case, Receiver<WriterMsg>)| {
                let (p, _case, _rx) = make();
                save(&format!("{what}-start"), p, Front::default());
                let (mut p, _case, _rx) = make();
                topic(&mut p);
                save(&format!("{what}-topic"), p, Front::default());
            };
            let only = |what: &str, make: &dyn Fn(&mut Settings, &Case)| {
                let (mut p, case, _rx) = begin(what);
                make(&mut p, &case);
                topic(&mut p);
                save(what, p, Front::default());
            };
            both("ready", &|| offered("p", &news(5, &lines)));
            only("off", &|_, _| ());
            only("looking", &|p, _| press_on(p, SET_DAILY));
            only("unpublished", &|p, case| {
                case.has_nothing();
                press_on(p, LOOK);
                case.at(cost::unix_now());
            });
            only("nothing", &|p, case| {
                press_on(p, SET_DAILY);
                case.has("0.0.1");
                look(p, case);
            });
            only("offline", &|p, case| {
                press_on(p, SET_DAILY);
                look(p, case);
            });
            both("open", &|| {
                let mut all = offered("p", &news(5, &lines));
                press_on(&mut all.0, WHAT);
                all
            });
            both("long", &|| {
                let mut all = offered("p", &news(5, &long));
                press_on(&mut all.0, WHAT);
                all
            });
            both("later", &|| {
                let mut all = offered("p", &news(5, &lines));
                press_on(&mut all.0, AWAY);
                all
            });
            both("hand", &|| offered("p", &news(900, &lines)));
            for (what, last) in [("loading", false), ("last", true)] {
                both(what, &|| {
                    let all = offered("p", &news(5, &lines));
                    all.1.loads(progress(last));
                    all
                });
            }
            both("failed", &|| {
                let all = offered("p", &news(5, &lines));
                all.1.loads(progress(false));
                all.1.ends(Err("Nothing was changed. What came is not the file that we have signed, so it was deleted.".into()));
                all
            });
            both("refused", &|| {
                let mut all = offered("p", &news(5, &lines));
                let why = "Photo Editor is suspended and would run again, because Task Control has to begin again for this. Resume it in Apps, then try again.";
                all.0.note(Row::Updates, why);
                all
            });
            // The menu, open, and the focus.
            let (mut p, _case, _rx) = begin("p");
            topic(&mut p);
            let w = (window.0 - 68.0 - 140.0).min(500.0);
            draw_in(&mut p, w, 100, &t, &mut Ui::default());
            press_on(&mut p, 0);
            let menu = match p.commands().pop() {
                Some(Cmd::Menu(menu)) => menu,
                _ => panic!("no menu"),
            };
            // Where it is in the whole window.
            let anchor = rect(window.0 - 16.0 - menu.anchor.w, 0.0, menu.anchor.w, 28.0);
            let y = 44.0 + 60.0 + menu.anchor.y;
            let menu = crate::ui::widgets::Menu {
                anchor: rect(anchor.x, y, anchor.w, 28.0),
                ..menu
            };
            let front = Front {
                menu: Some(menu),
                ..Front::default()
            };
            save("menu", p, front);
            let (p, _case, _rx) = offered("p", &news(5, &lines));
            let front = Front {
                focus: Some(id(GO)),
                hot: Some(id(WHAT)),
                ..Front::default()
            };
            save("focus", p, front);
            // Not installed. `QueryDone` would ask the program.
            let (mut p, _rx) = lively(false);
            p.update = Some(Shown::NotInstalled);
            topic(&mut p);
            let mut ui = Ui::default();
            shot(
                &format!("update-{name}-{size}notinstalled"),
                &mut p,
                w,
                None,
                zoom,
                &t,
                &mut ui,
            );
        }
    }
}
