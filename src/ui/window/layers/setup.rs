//! The setup of the first start as the user goes through it. What changes the PC is only noted.

use std::sync::mpsc::Receiver;

use super::*;
use crate::place::Progress;
use crate::recorder::{SETUP as MARK, SETUP_NEW};
use crate::setup::taskmgr::Redirect;
use crate::ui::welcome::tests::{fake, plan, restart};
use crate::ui::welcome::OWNER;

/// Only a name.
const FOLDER: &str = r"C:\ProgramData\Task Control";

/// A window in which it has come by itself.
fn first(size: (f32, f32)) -> (Bench, Receiver<WriterMsg>) {
    restart();
    fake().done();
    // Nobody writes there: no writer runs.
    let shared = Shared::new(Some(FOLDER.into()));
    let mut b = Bench::with(shared, size, 1.0);
    let (tx, rx) = std::sync::mpsc::channel();
    b.win.shared.writer.set(tx).ok().unwrap();
    lock(&b.win.shared.settings).insert(MARK.into(), SETUP_NEW.into());
    b.win.handle(WM_SETTINGS, WPARAM(0), LPARAM(0));
    b.win.setup.as_mut().expect("it came").pretend(true, false);
    b.win
        .setup
        .as_mut()
        .unwrap()
        .answer_redirect(Redirect::NotInstalled);
    b.win.dirty = true;
    b.draw();
    (b, rx)
}

/// What was stored, without the questions.
fn stored(rx: &Receiver<WriterMsg>) -> Vec<String> {
    let all = rx.try_iter().filter_map(|m| match m {
        WriterMsg::Setting(key, value) => Some(format!("{key}={value}")),
        WriterMsg::Query(..) => None,
        _ => Some("something else".into()),
    });
    all.collect()
}

impl Bench {
    fn find(&self, name: &str) -> Option<Widget> {
        let mut all = self.win.ui.widgets.iter();
        let mine = |w: &&Widget| owner(w.id) == Some(OWNER) && w.role != Role::Text;
        all.find(|w| mine(w) && w.name.starts_with(name)).cloned()
    }

    fn tap(&mut self, name: &str) {
        let w = self.find(name).unwrap_or_else(|| panic!("no {name}"));
        self.click_on(w.id);
    }

    /// What is said on the card.
    fn says(&self) -> String {
        let all = self.win.ui.widgets.iter();
        let mine = all.filter(|w| owner(w.id) == Some(OWNER));
        let mine = mine.map(|w| format!("{} {}", w.name, w.value));
        mine.collect::<Vec<_>>().join("\n")
    }

    fn finish_work(&mut self) {
        let begun = Instant::now();
        while self.win.setup.as_ref().is_some_and(|s| s.is_working()) {
            assert!(begun.elapsed() < Duration::from_secs(10), "it hangs");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The last answer comes after that.
        for _ in 0..200 {
            std::thread::sleep(Duration::from_millis(1));
            self.win.take_replies();
        }
        self.win.dirty = true;
        self.draw();
    }
}

/// Every choice there is on every step, and the way back. Then the window is closed.
#[test]
fn nothing_is_changed_before_start() {
    for end in 0..5 {
        let (mut b, rx) = first(MINIMUM);
        for step in 0..=end {
            let names: &[&str] = match step {
                0 => &["Theme: Light", "Theme: Dark", "Accent color: Purple"],
                1 => &[
                    "Just try it",
                    "Install it",
                    "Replace Windows",
                    "Tell me about new versions",
                    "Tell me about new versions",
                    "Change the folder",
                ],
                2 => &["CPU temperature", "Windows notifications"],
                3 => &["Price for one kWh", "Currency"],
                _ => &[],
            };
            for name in names {
                b.tap(name);
                match *name {
                    "Change the folder" => {
                        let setup = b.win.setup.as_mut().unwrap();
                        setup.answer_folder(Ok(Some(plan(false))));
                        b.win.dirty = true;
                        b.draw();
                    }
                    "Price for one kWh" => b.typed("0,3"),
                    "Currency" => b.typed("EUR"),
                    _ => {}
                }
            }
            if step > 0 {
                b.tap("Back");
                b.tap("Next");
            }
            if step < end {
                b.tap("Next");
            }
        }
        if end == 4 {
            let says = b.says();
            for what in [
                "0.3",
                "PawnIO",
                "Replace Windows Task Manager",
                "Tell me about new versions",
                "Install Task Control",
            ] {
                assert!(says.contains(what), "{what}: {says}");
            }
            assert!(says.contains(r"D:\Data\Task Control"), "{says}");
            assert!(b.find("Start").is_some());
        }
        drop(b);
        assert_eq!(fake().done(), [""; 0], "step {end}");
        let all = stored(&rx);
        let ours = |s: &String| {
            ["theme=", "accent_", "setup="]
                .iter()
                .any(|k| s.starts_with(k))
        };
        assert!(all.iter().all(ours), "step {end}: {all:?}");
        assert_eq!(all[0], "setup=once");
    }
    restart();
    update_saved(|s| (s.mode, s.accents) = (None, [None; 2]));
}

#[test]
fn start_does_it_in_order_and_says_what_did_not_work() {
    let (mut b, rx) = first(DEFAULT);
    b.tap("Next");
    b.tap("Replace Windows");
    b.tap("Next");
    b.tap("CPU temperature");
    b.tap("Next");
    b.typed("0.3");
    b.key(VK_RETURN);
    *lock(&fake().fails) = vec![("Temp", "The driver was refused.")];
    b.tap("Start");
    assert!(stored(&rx).contains(&"setup=done".into()), "first of all");
    b.finish_work();
    let log = fake().done();
    let begins = [
        "Price",
        "Notify(true)",
        "Updates(true)",
        "Temp(true)",
        "Replace(true)",
        "Install",
    ];
    assert_eq!(log.len(), begins.len(), "{log:?}");
    assert!(
        log.iter().zip(begins).all(|(l, b)| l.starts_with(b)),
        "{log:?}"
    );
    let says = b.says();
    assert!(says.contains("The driver was refused."), "{says}");
    assert!(says.contains("One thing did not work"), "{says}");
    // The window is closed and opened: how it went is still to be seen.
    let shared = b.win.shared.clone();
    assert!(welcome::at_opening(&shared).is_some());
    lock(&fake().fails).clear();
    b.tap("Try again");
    b.finish_work();
    assert_eq!(fake().done(), ["Temp(true)"]);
    assert!(b.says().contains("All set"), "{}", b.says());
    b.tap("Done");
    assert!(b.win.setup.is_none() && welcome::at_opening(&shared).is_none());
    // The page is in use again.
    assert!(b.win.ui.get(COG).is_some());
    restart();
}

#[test]
fn only_settings_need_no_more_clicks() {
    let (mut b, _rx) = first(DEFAULT);
    b.tap("Next");
    b.tap("Just try it");
    assert!(b.find("Replace Windows").is_some_and(|w| !w.enabled));
    assert!(b.find("Tell me about new versions").is_none());
    for _ in 0..3 {
        b.tap("Next");
    }
    b.tap("Start");
    b.finish_work();
    assert_eq!(fake().done(), ["Notify(true)"]);
    assert!(b.win.setup.is_none());
    restart();
}

/// Enter all the way for the hurried, and Tab gets to everything, which can be seen then.
#[test]
fn the_setup_can_be_used_by_keyboard_alone() {
    let (mut b, _rx) = first(MINIMUM);
    for step in 1..=5 {
        assert!(b.win.ui.dialog.starts_with(&format!("Step {step} of 5.")));
        let start = b.win.ui.focus;
        let all = b.win.ui.widgets.iter();
        let mut left: Vec<Widget> = all.filter(|w| w.focusable()).cloned().collect();
        assert!(
            left.iter().any(|w| w.id == CLOSE),
            "the window can be closed"
        );
        assert!(!left.iter().any(|w| w.id == COG));
        let mut radios = 0;
        for _ in 0..30 {
            b.win.key(VK_TAB.0, false, false, false);
            b.draw();
            let w = b.win.ui.focused().cloned().expect("something");
            assert!(w.rect.h >= 26.0, "{step}: hidden: {w:?}");
            radios += usize::from(left.iter().any(|l| l.id == w.id && l.role == Role::Radio));
            left.retain(|l| l.id != w.id);
        }
        left.retain(|l| l.role != Role::Radio);
        assert!(left.is_empty(), "{step}: {left:?}");
        assert_eq!(
            radios,
            [2, 2, 0, 0, 0][step - 1],
            "one stop for each question"
        );
        b.focus(start.unwrap());
        if step < 5 {
            b.key(VK_RETURN);
        }
    }
    assert!(b.find("Start").is_some());
    for step in (1..5).rev() {
        b.key(VK_ESCAPE);
        assert!(b.win.ui.dialog.starts_with(&format!("Step {step} of 5.")));
    }
    b.key(VK_ESCAPE);
    assert!(b.win.setup.is_none(), "closed for now");
    restart();
}

#[test]
fn a_wrong_price_stays_and_says_why() {
    let (mut b, _rx) = first(DEFAULT);
    for _ in 0..3 {
        b.tap("Next");
    }
    b.typed("abc,");
    b.tap("Next");
    if b.win.ui.dialog.starts_with("Step 4") {
        assert!(b.says().contains("Enter a number"), "{}", b.says());
    }
    b.tap("Back");
    b.tap("Next");
    assert_eq!(b.find("Price for one kWh").unwrap().value, "");
    b.typed("0.3");
    b.tap("Next");
    assert!(b.says().contains("0.3"));
    restart();
}

/// On every step in every size: inside the card, not over each other, and high enough to hit.
#[test]
fn nothing_overlaps_in_the_setup() {
    for size in [DEFAULT, MINIMUM, (640.0, 420.0)] {
        let (mut b, _rx) = first(size);
        for step in 1..=5 {
            let all = b.win.ui.widgets.iter();
            let mine = all.filter(|w| owner(w.id) == Some(OWNER) && w.rect.h > 0.0);
            let mine: Vec<Widget> = mine.cloned().collect();
            for (i, a) in mine.iter().enumerate() {
                let r = a.rect;
                assert!(r.x >= 0.0 && r.x + r.w <= size.0 && r.y >= TITLE_H, "{a:?}");
                assert!(r.y + r.h <= size.1, "{size:?} {step}: {a:?}");
                for b in &mine[i + 1..] {
                    let o = b.rect;
                    let apart = r.x + r.w <= o.x + 0.5
                        || o.x + o.w <= r.x + 0.5
                        || r.y + r.h <= o.y + 0.5
                        || o.y + o.h <= r.y + 0.5;
                    assert!(apart, "{size:?} {step}: {a:?} {b:?}");
                }
            }
            if step == 2 {
                // Also where it is scrolled out of sight.
                b.focus(b.find("Change the folder").unwrap().id);
                b.key(VK_RETURN);
                let setup = b.win.setup.as_mut().unwrap();
                setup.answer_folder(Err("This folder is on a drive that can be removed.".into()));
                b.win.dirty = true;
                b.draw();
                assert!(b.says().contains("can be removed"));
            }
            if step < 5 {
                b.tap("Next");
            }
        }
    }
    restart();
}

/// One sheet for each look: the five steps, at work, and after a failure.
#[test]
#[ignore = "saves pictures"]
fn setup_visual() {
    let looks: [(&str, Mode, (f32, f32), f32); 5] = [
        ("dark", Mode::Dark, DEFAULT, 1.0),
        ("light", Mode::Light, DEFAULT, 1.0),
        ("small", Mode::Dark, MINIMUM, 1.0),
        ("big", Mode::Light, MINIMUM, 1.5),
        ("contrast", Mode::Dark, DEFAULT, 1.0),
    ];
    let mut shared = crate::ui::gallery::desk(true);
    Arc::get_mut(&mut shared).unwrap().data_dir = Some(FOLDER.into());
    let (tx, _rx) = std::sync::mpsc::channel();
    let _ = shared.writer.set(tx);
    for (look, mode, size, scale) in looks {
        restart();
        lock(&shared.settings).insert(MARK.into(), SETUP_NEW.into());
        let make = Make {
            ready: Page::ALL.to_vec(),
            panel: Box::new(screens::panel),
            ..Make::only(Box::new(crate::ui::monitor::Monitor::new(shared.clone())))
        };
        let mut win = Window::new(shared.clone(), make, Some((96.0 * scale) as u32));
        win.mode = mode;
        let contrast = look == "contrast";
        (win.active, win.glass, win.clear) = (true, !contrast, !contrast);
        win.theme = theme::resolve(mode, Accent::Teal);
        if contrast {
            contrast_theme(&mut win.theme, |i| match i {
                COLOR_WINDOW | COLOR_BTNFACE => Color(0xFF00_0000),
                COLOR_HIGHLIGHT | COLOR_HOTLIGHT => Color(0xFFFF_FF00),
                COLOR_HIGHLIGHTTEXT => Color(0xFF00_0000),
                _ => Color(0xFFFF_FFFF),
            });
        } else {
            win.theme = win.theme.on_glass();
        }
        let (w, h) = ((size.0 * scale) as u32, (size.1 * scale) as u32);
        let mut g = Gfx::offscreen_clear(w, h, 96.0 * scale).expect("gfx");
        let desktop = testutil::desktop(w as usize, h as usize, win.theme.dark);
        let mut save = |win: &mut Window, what: &str| {
            for _ in 0..3 {
                win.dirty = true;
                win.draw(&mut g, size, false);
                assert!(!g.end());
                win.tell_focus();
            }
            g.lay_over(&desktop);
            g.save_bmp(&out_dir().join(format!("setup-{look}-{what}.bmp")));
        };
        let act = |win: &mut Window, name: &str| {
            let all = win.ui.widgets.iter();
            let mut mine = all.filter(|w| owner(w.id) == Some(OWNER) && w.role != Role::Text);
            let id = mine.find(|w| w.name.starts_with(name)).expect(name).id;
            win.activate(id);
        };
        let setup = win.setup.as_mut().expect("it came");
        setup.pretend(true, false);
        setup.answer_redirect(Redirect::NotInstalled);
        save(&mut win, "1");
        act(&mut win, t!("Next"));
        save(&mut win, "2");
        act(&mut win, t!("Replace Windows Task Manager"));
        let mut all = win.ui.widgets.iter();
        let field = all.find(|w| w.name.starts_with(t!("Days or months that are kept")));
        win.ui.focus = field.map(|w| w.id);
        win.tell_focus();
        for c in "30".chars() {
            win.char(c as u16);
        }
        save(&mut win, "2-keep");
        act(&mut win, t!("Next"));
        save(&mut win, "3");
        act(&mut win, t!("CPU temperature"));
        act(&mut win, t!("Next"));
        save(&mut win, "4a");
        for c in "0.30".chars() {
            win.char(c as u16);
        }
        save(&mut win, "4");
        act(&mut win, t!("Next"));
        win.setup.as_mut().unwrap().choose_folder(Some(plan(false)));
        save(&mut win, "5");
        let fake = fake();
        *lock(&fake.holds) = Some("Folder");
        *lock(&fake.fails) = vec![(
            "Temp",
            "Windows did not accept the driver PawnIO. Restart the PC and try again.",
        )];
        crate::place::pretend(Some(Progress {
            done: 310 << 20,
            total: 1 << 30,
            last: false,
        }));
        act(&mut win, t!("Start", "verb"));
        std::thread::sleep(Duration::from_millis(100));
        save(&mut win, "6-work");
        crate::place::pretend(None);
        *lock(&fake.holds) = None;
        while win.setup.as_ref().unwrap().is_working() {
            std::thread::sleep(Duration::from_millis(5));
        }
        win.take_replies();
        save(&mut win, "7-failed");
        lock(&fake.fails).clear();
        let again = tf!("Try again: {name}", name = "");
        act(&mut win, again.split(':').next().unwrap());
        while win.setup.as_ref().unwrap().is_working() {
            std::thread::sleep(Duration::from_millis(5));
        }
        win.take_replies();
        save(&mut win, "8-done");
        let mut again = welcome::again(&shared);
        again.pretend(true, true);
        again.answer_redirect(Redirect::Other);
        win.open_setup(again);
        win.setup_in.set(1.0);
        save(&mut win, "9-again");
        act(&mut win, t!("Next"));
        save(&mut win, "9-again2");
        win.setup = None;
        win.about = true;
        save(&mut win, "9-about");
    }
    restart();
}
