//! Updates as the whole window tells of them: the mark in the rail, and the About card.

use super::*;
use crate::ui::cost::unix_now;
use crate::update::look::tests::Case;
use crate::update::{is_on, later, BASE};

const NAME: &str = "Settings, a new version is ready";

/// The installed copy with the real Settings, and what stands in for GitHub.
fn begin(test: &str) -> (Bench, Case, std::sync::mpsc::Receiver<WriterMsg>) {
    let (mut b, rx) = settings_in(MINIMUM, 1.0);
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
fn about_checks_and_leads_to_the_new_version() {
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
    assert_eq!(says(&b), "Version 900.0.0 is ready");
    // The same button leads to it, also with the keyboard still on it.
    assert_eq!(b.win.ui.get(CHECK).unwrap().name, "Show");
    b.click_on(CHECK);
    assert!(!b.win.about);
    assert_eq!(b.open(), Some(Panel::Setting(settings::Row::Updates)));
    assert!(b.there("Update"));

    // Not installed: how to get them, and nothing to click in vain.
    b.win.run(ABOUT);
    b.win.update = Some(Shown::NotInstalled);
    b.draw();
    assert_eq!(says(&b), "Install Task Control to get updates.");
    assert!(b.win.ui.get(CHECK).is_none());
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
            let make = Make {
                ready: Page::ALL.to_vec(),
                panel: Box::new(screens::panel),
                ..Make::only(Box::new(crate::ui::monitor::Monitor::new(shared.clone())))
            };
            let mut win = Window::new(shared.clone(), make, Some(96));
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
            win.about = false;
            save(&mut win, "rail");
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
                win.update = Some(shown);
                save(&mut win, &format!("about-{what}"));
            }
        }
    }
}
