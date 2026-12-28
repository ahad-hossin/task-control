//! Tests of the settings.

use super::find::keys_of;
use super::*;
use crate::lang::Lang;
use crate::model::{Row as Second, SysVals};
use crate::ui::gfx::testutil::out_dir;
use crate::ui::gfx::Align;
use crate::ui::kit::font;
use crate::ui::theme::{resolve, Accent, Color, Mode};
use crate::ui::widgets::{rule, Role};
use crate::ui::window;

mod update;

fn panel() -> (Settings, Receiver<WriterMsg>) {
    let shared = Shared::new(Some(out_dir()));
    let (tx, rx) = channel();
    shared.writer.set(tx).ok().unwrap();
    (Settings::new(&shared, true), rx)
}

fn stored(rx: &Receiver<WriterMsg>) -> Vec<(String, String)> {
    let msgs = rx.try_iter().map(|m| match m {
        WriterMsg::Setting(key, value) => (key, value),
        _ => panic!("not a setting"),
    });
    msgs.collect()
}

fn set(p: &Settings, key: &str, value: &str) {
    lock(&p.shared.settings).insert(key.into(), value.into());
}

fn press(p: &mut Settings, vk: VIRTUAL_KEY) -> bool {
    p.on_event(&Event::Key {
        vk: vk.0,
        ctrl: false,
        shift: false,
    })
}

fn light() -> Theme {
    resolve(Mode::Light, Accent::Teal)
}

#[test]
fn numbers_are_checked() {
    let whole = |s| check(Takes::Whole(40, 120), s);
    for (text, value) in [
        ("", ""),
        (" ", ""),
        ("40", "40"),
        ("120", "120"),
        ("090", "90"),
    ] {
        assert_eq!(whole(text), Ok(value.into()), "{text}");
    }
    for text in ["39", "121", "90.5", "90,5", "-50", "x", "99999999999"] {
        assert_eq!(
            whole(text),
            Err("Enter a whole number from 40 to 120.".into())
        );
    }
    let price = |s| check(Takes::Decimal(1000), s);
    for (text, value) in [
        ("0,30", "0.3"),
        ("0.305", "0.305"),
        (".5", "0.5"),
        ("12", "12"),
    ] {
        assert_eq!(price(text), Ok(value.into()), "{text}");
    }
    for text in [",", "1001", "NaN", "inf", "-1"] {
        assert!(price(text).is_err(), "{text}");
    }
    assert_eq!(check(Takes::Text(3), " kr "), Ok("kr".into()));
    assert!(check(Takes::Text(3), "kr\u{e4}n").is_err());
}

/// Each switch, choice and tab: shows what somebody else has stored, and stores the other.
#[test]
fn what_can_be_switched_is_stored() {
    let (mut p, rx) = panel();
    for row in [Row::AskKill, Row::AskDisable, Row::PauseRules, Row::Full] {
        let (key, on) = row.switch_key().unwrap();
        let other = |on| if on { "0" } else { "1" }.to_string();
        let shown = |p: &Settings| p.control(row);
        let is = |on| Control::Switch { on, enabled: true };
        assert_eq!(shown(&p), is(on), "{key}: the default");
        set(&p, key, &other(on));
        assert_eq!(shown(&p), is(!on), "{key}");
        p.on_event(&Event::Action(row.id(0)));
        assert_eq!(shown(&p), is(on), "{key}");
        assert_eq!(stored(&rx), [(key.into(), other(!on))]);
    }
    p.on_event(&Event::Action(Row::TempUnit.id(MORE + 1)));
    assert_eq!(stored(&rx), [("temp_unit".into(), "f".into())]);

    for i in 0..8 {
        p.on_event(&Event::Action(Row::Tabs.id(MORE + i)));
    }
    let hidden = p.setting("tabs_hidden");
    assert_eq!(hidden, "cpu,memory,disk,gpu,net,processes,temp");
    assert_eq!(p.notes, [(Row::Tabs, "One tab has to stay.".into())]);
    p.on_event(&Event::Action(Row::Tabs.id(MORE + 1)));
    assert_eq!(p.setting("tabs_hidden"), "cpu,disk,gpu,net,processes,temp");
}

#[test]
fn boxes_store_what_is_right_and_put_back_what_is_not() {
    let (mut p, rx) = panel();
    // Those two store by themselves, and are tested for themselves.
    let others = |f: &&Field| !matches!(f.row, Row::Wall | Row::Keep);
    for f in FIELDS.iter().filter(others) {
        let id = f.row.id(f.part);
        set(&p, f.key, "80");
        p.on_event(&Event::Focus(Some(id)));
        assert_eq!(p.edit.as_ref().unwrap().1.text, "80", "{}", f.key);
        p.on_event(&Event::Char('7'));
        press(&mut p, VK_LEFT);
        press(&mut p, VK_BACK);
        press(&mut p, VK_BACK);
        // Leaving the box is enough.
        p.on_event(&Event::Focus(None));
        let wrong = matches!(f.takes, Takes::Whole(..));
        assert_eq!(p.notes.iter().any(|n| n.0 == f.row), wrong, "{}", f.key);
        assert_eq!(p.setting(f.key), if wrong { "80" } else { "7" });
        assert_eq!(stored(&rx).len(), usize::from(!wrong));
        p.notes.clear();
    }
    // Enter stores and stays. Esc puts back first, and then is for the panel.
    p.on_event(&Event::Focus(Some(Row::Supply.id(0))));
    press(&mut p, VK_BACK);
    p.on_event(&Event::Char('5'));
    assert!(press(&mut p, VK_RETURN));
    assert_eq!(stored(&rx), [("psu_efficiency".into(), "85".into())]);
    p.on_event(&Event::Char('5'));
    assert!(press(&mut p, VK_ESCAPE));
    assert_eq!(p.edit.as_ref().unwrap().1.text, "85");
    assert!(!press(&mut p, VK_ESCAPE));
    p.on_event(&Event::Focus(None));
    assert!(stored(&rx).is_empty() && !press(&mut p, VK_RETURN));
}

#[test]
fn what_changes_much_asks_first() {
    let (mut p, rx) = panel();
    p.installed = false;
    p.redirect = Some(Redirect::Off);
    for (row, title) in [
        (Row::Start, "Install Task Control?"),
        (Row::Taskmgr, "Replace Task Manager?"),
        (Row::CpuTemp, "Turn on CPU temperature?"),
        (Row::Clear, "Clear the history?"),
        (Row::Dumps, "Delete all memory dumps?"),
    ] {
        p.on_event(&Event::Action(row.id(0)));
        let Some(Cmd::Ask(d)) = p.commands().pop() else {
            panic!("{row:?} does not ask");
        };
        assert_eq!((d.title.as_str(), d.owner), (title, 6));
        p.on_event(&Event::Answer {
            tag: d.tag,
            button: 0,
            checked: false,
        });
        assert!(p.busy.is_empty() && p.clearing.is_none(), "{row:?}");
    }
    assert_eq!(rx.try_iter().count(), 0);

    // What the user has to know before saying yes.
    let text = |p: &mut Settings, row: Row| {
        p.on_event(&Event::Action(row.id(0)));
        match p.commands().pop() {
            Some(Cmd::Ask(d)) => d.text,
            _ => panic!("{row:?} does not ask"),
        }
    };
    let replace = text(&mut p, Row::Taskmgr);
    assert!(replace.contains("Some antivirus programs report this setting"));
    assert!(replace.contains("Win+Ctrl+A opens Task Control without it"));
    let driver = text(&mut p, Row::CpuTemp);
    assert!(driver.contains("installs PawnIO, a small signed driver that comes with Task Control"));
    assert!(driver.contains("removed again when you switch this off or uninstall Task Control"));

    // Yes does it; switching off again does not ask.
    let yes = |p: &mut Settings, row: Row| {
        p.on_event(&Event::Answer {
            tag: row as u32,
            button: 1,
            checked: false,
        });
        p.busy.drain(..).map(|b| b.1).collect::<Vec<_>>()
    };
    assert_eq!(yes(&mut p, Row::Taskmgr), [Row::Taskmgr]);
    assert_eq!(yes(&mut p, Row::CpuTemp), [Row::CpuTemp]);
    assert_eq!(yes(&mut p, Row::Dumps), [Row::Dumps]);
    p.redirect = Some(Redirect::On);
    set(&p, "cpu_temp", "1");
    for row in [Row::Taskmgr, Row::CpuTemp] {
        p.on_event(&Event::Action(row.id(0)));
        assert!(p.commands().is_empty(), "{row:?}");
        assert_eq!(p.busy.drain(..).count(), 1, "{row:?}");
    }
}

/// Nothing holds before "Apply", and what deletes something is asked about first.
#[test]
fn old_history_goes_only_after_a_yes() {
    let (mut p, rx) = panel();
    let id = |part| Row::Keep.id(part);
    let enter = |p: &mut Settings, text: &str| {
        p.on_event(&Event::Focus(Some(id(0))));
        p.edit.as_mut().unwrap().1.text = text.into();
        p.on_event(&Event::Focus(None));
    };
    let asked = |p: &mut Settings| p.commands().iter().any(|c| matches!(c, Cmd::Ask(_)));
    enter(&mut p, "30");
    assert!(p.keep_waits() && stored(&rx).is_empty());
    p.on_event(&Event::Action(id(APPLY)));
    assert!(asked(&mut p) && stored(&rx).is_empty());
    p.on_event(&Event::Answer {
        tag: Row::Keep as u32,
        button: 1,
        checked: false,
    });
    let Ok(WriterMsg::Setting(key, value)) = rx.try_recv() else {
        panic!("not stored");
    };
    assert_eq!((key.as_str(), value.as_str()), (db::KEEP, "30d"));
    // Only then the rest, which reads what is stored.
    assert!(matches!(rx.try_recv(), Ok(WriterMsg::Db(..))));
    let job = p.trimming.unwrap();
    assert!(p.on_reply(job, Reply::Done) && !p.keep_waits());
    let _ = rx.try_iter().count();

    // More is kept: no question. As much as before: nothing to do.
    p.on_event(&Event::Action(id(MORE + 1)));
    assert!(p.keep_waits());
    p.on_event(&Event::Action(id(APPLY)));
    assert!(!asked(&mut p));
    assert_eq!(stored(&rx), [(db::KEEP.to_string(), "30m".to_string())]);
    p.on_event(&Event::Action(id(MORE + 1)));
    assert!(!p.keep_waits());
    // Nonsense changes nothing, and nothing entered keeps everything.
    enter(&mut p, "0");
    assert!(!p.keep_waits() && p.notes.iter().any(|n| n.0 == Row::Keep));
    enter(&mut p, "");
    p.on_event(&Event::Action(id(APPLY)));
    assert!(!asked(&mut p));
    assert_eq!(stored(&rx), [(db::KEEP.to_string(), String::new())]);
}

#[test]
fn clearing_empties_the_file_and_the_ring() {
    let dir = std::env::temp_dir().join(format!("tc-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut db = db::open(&dir).unwrap().0.unwrap();
    let (mut p, rx) = panel();
    lock(&p.shared.live).ring.push_back(Second {
        t: 1,
        sys: SysVals::default(),
        dev: Vec::new(),
        by_dev: Vec::new(),
        apps: Vec::new(),
    });
    p.on_event(&Event::Answer {
        tag: Row::Clear as u32,
        button: 1,
        checked: false,
    });
    assert_eq!(p.control(Row::Clear), Control::Word("Clearing\u{2026}"));
    let Ok(WriterMsg::Db(job, id)) = rx.try_recv() else {
        panic!("no job");
    };
    let reply = job(&mut db).unwrap();
    assert!(lock(&p.shared.live).ring.is_empty());
    assert!(p.on_reply(id, reply));
    assert_eq!(p.notes[0].1, "The history is cleared.");
    // And when it does not work:
    p.clearing = Some(9);
    p.on_reply(9, Reply::Failed);
    assert_eq!(p.notes[0].1, NOT_CLEARED);
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

/// Never with real keys: a message-only window of this test takes the messages.
#[test]
fn our_shortcuts_are_released_while_new_ones_are_pressed() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE,
    };
    let (mut p, rx) = panel();
    // SAFETY: a window of this thread, destroyed below.
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            None,
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .unwrap();
    p.shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
    let told = || {
        let mut all = Vec::new();
        let mut m = MSG::default();
        // SAFETY: plain call for our own window.
        while unsafe { PeekMessageW(&mut m, Some(hwnd), WM_KEYS, WM_KEYS, PM_REMOVE) }.as_bool() {
            all.push(m.wParam.0);
        }
        all
    };
    let button = |i: u32| Event::Action(Row::Shortcuts.id(MORE + i));
    p.on_event(&button(1));
    assert_eq!(told(), [1]);
    p.on_event(&button(0));
    assert!(told().is_empty(), "it waits already");
    // Esc keeps the old ones, and they work again.
    assert!(press(&mut p, VK_ESCAPE));
    assert_eq!((told(), stored(&rx).len()), (vec![0], 0));
    // New ones are stored first.
    p.on_event(&button(1));
    let key = |vk: u16| Event::Key {
        vk,
        ctrl: true,
        shift: true,
    };
    p.on_event(&key(b'P' as u16));
    assert_eq!(told(), [1, 0]);
    assert_eq!(stored(&rx).len(), 1);
    // The same for the other one is refused.
    p.on_event(&button(0));
    p.on_event(&key(b'P' as u16));
    assert!(p.notes[0].1.contains("already has these keys"));
    assert!(stored(&rx).is_empty());
    // Leaving the button and closing the panel end it too.
    told();
    p.on_event(&button(0));
    p.on_event(&Event::Focus(None));
    assert_eq!(told(), [1, 0]);
    p.on_event(&button(0));
    // No window of this test is the active one.
    p.on_event(&Event::Tick);
    assert_eq!(told(), [1, 0]);
    p.on_event(&button(0));
    drop(p);
    assert_eq!(told(), [1, 0]);
    // SAFETY: ours, from this thread.
    let _ = unsafe { DestroyWindow(hwnd) };
}

#[test]
fn a_switch_shows_what_windows_has() {
    let (mut p, _rx) = panel();
    let t = light();
    assert_eq!(p.control(Row::Start), Control::Word("Reading\u{2026}"));
    let answer = |p: &mut Settings, got: Vec<Got>| {
        p.busy.push((5, Row::Start));
        got.into_iter().for_each(|g| p.to.send(g).unwrap());
        assert!(p.on_reply(5, Reply::Done));
    };
    answer(&mut p, vec![Got::Logon(Ok(false))]);
    let off = Control::Switch {
        on: false,
        enabled: true,
    };
    assert_eq!(p.control(Row::Start), off);
    // It was refused: still off, and the reason is there.
    let why = Got::Note(Row::Start, "Access is denied.".into());
    answer(&mut p, vec![Got::Logon(Ok(false)), why]);
    assert_eq!(p.control(Row::Start), off);
    assert_eq!(p.notes, [(Row::Start, "Access is denied.".into())]);
    answer(&mut p, vec![Got::Logon(Err("Not ours".into()))]);
    assert_eq!(p.control(Row::Start), Control::None);
    assert_eq!(p.words(Row::Start, &t).2, "Not ours");
    assert!(!p.on_reply(77, Reply::Done), "not asked here");
}

/// Draws the panel as the window does, `w` wide, and checks its widgets.
fn draw_in(p: &mut Settings, w: f32, zoom: u32, t: &Theme, ui: &mut Ui) -> Gfx {
    let s = zoom as f32 / 100.0;
    // Twice: the first time the height is not known.
    let mut h = 400.0;
    let mut picture = None;
    for _ in 0..2 {
        let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
        g.begin(t.panel);
        ui.begin();
        p.scroll(0.0);
        p.draw(&mut g, ui, rect(16.0, 0.0, w - 32.0, h), t);
        p.scroll(0.0);
        assert!(!g.end(), "lost target");
        picture = Some(g);
        h = p.height();
    }
    for (i, a) in ui.widgets.iter().enumerate() {
        let r = a.rect;
        // Buttons without a ground stand a little further out, so that their text lines up.
        assert!(r.x >= 7.9 && r.x + r.w <= w - 7.9, "{a:?}");
        assert!(r.y >= 0.0 && r.y + r.h <= h && r.w > 8.0, "{a:?}");
        assert!(!a.name.is_empty(), "{a:?}");
        assert!(!a.focusable() || r.h >= 26.0, "too low to hit: {a:?}");
        for b in &ui.widgets[i + 1..] {
            let o = b.rect;
            assert_ne!(a.id, b.id, "{a:?}");
            let apart = r.x + r.w <= o.x + 0.01
                || o.x + o.w <= r.x + 0.01
                || r.y + r.h <= o.y + 0.01
                || o.y + o.h <= r.y + 0.01;
            assert!(apart, "{a:?} over {b:?}");
        }
    }
    picture.unwrap()
}

/// The widgets at both widths that the panel can have: in the usual and in the smallest window.
fn draw(p: &mut Settings, t: &Theme) -> Ui {
    let mut ui = Ui::default();
    draw_in(p, 432.0, 150, t, &mut ui);
    draw_in(p, 500.0, 100, t, &mut ui);
    ui
}

/// The panel with the data folder `dir` in this state.
fn placed(dir: &str, given: bool, trouble: Option<Trouble>) -> Settings {
    let shared = Shared::new(trouble.is_none().then(|| dir.into()));
    let standard = !given && dir == single::DATA_DIR;
    let place = Place {
        dir: dir.into(),
        given,
        standard,
        trouble,
    };
    shared.place.set(place).unwrap();
    let mut p = Settings::new(&shared, true);
    p.lead(Row::History);
    p.lit = None;
    p.size = Some(Some(1_288_490_188));
    p
}

fn a_plan(there: bool) -> Plan {
    Plan {
        from: single::DATA_DIR.into(),
        to: r"D:\Data\Task Control".into(),
        bytes: 3_328_599_654,
        dumps: true,
        there,
        begin: false,
    }
}

#[test]
fn the_data_folder_is_shown_and_changed() {
    let t = light();
    let buttons = |p: &mut Settings| {
        let ui = draw(p, &light());
        let mine = ui.widgets.iter().filter(|w| {
            (Row::History.id(0)..Row::History.id(0x10)).contains(&w.id) && w.focusable()
        });
        mine.map(|w| w.id - Row::History.id(0)).collect::<Vec<_>>()
    };
    let mut p = placed(r"D:\Data\Task Control", false, None);
    assert_eq!(p.history_text(), "D:\\Data\\Task Control");
    assert_eq!(p.history_summary(), ("1.2 GB on drive D".into(), false));
    assert_eq!(buttons(&mut p), [0]);
    // Given at the start: no button, and the reason.
    let mut p = placed(r"D:\x", true, None);
    assert!(p.history_text().contains("--data") && buttons(&mut p).is_empty());
    // What helps depends on what is wrong and on whether there is another place.
    let e = r"E:\Task Control";
    let mut p = placed(e, false, Some(Trouble::Missing));
    assert_eq!(buttons(&mut p), [AGAIN, CHOOSE, STANDARD]);
    let mut p = placed(single::DATA_DIR, false, Some(Trouble::Rights));
    assert_eq!(buttons(&mut p), [REPAIR, CHOOSE]);
    let not_ours = || Trouble::NotOurs(r"E:\Task Control\a.txt is not from Task Control".into());
    let mut p = placed(e, false, Some(not_ours()));
    assert_eq!(buttons(&mut p), [CHOOSE, AGAIN, STANDARD]);
    assert!(p
        .history_text()
        .contains("a.txt is not from Task Control. So"));
    let mut p = placed(e, true, Some(not_ours()));
    assert_eq!(buttons(&mut p), [AGAIN]);
    let mut p = placed(single::DATA_DIR, false, Some(Trouble::Unsafe));
    assert_eq!(buttons(&mut p), [AGAIN, CHOOSE]);

    // Choosing, a refusal, and the question. Nothing happens before its answer.
    let mut p = placed(single::DATA_DIR, false, None);
    let answer = |p: &mut Settings, got: Got| {
        p.on_event(&Event::Action(Row::History.id(0)));
        assert_eq!(p.control(Row::History), Control::Word("Choosing\u{2026}"));
        let id = p.busy.last().unwrap().0;
        p.to.send(got).unwrap();
        assert!(p.on_reply(id, Reply::Done) && p.placing.is_none());
    };
    answer(&mut p, Got::Plan(None));
    assert!(p.commands().is_empty() && p.notes.is_empty());
    answer(&mut p, Got::Note(Row::History, "No.".into()));
    assert_eq!(p.notes, [(Row::History, "No.".into())]);
    for (there, title) in [
        (false, "Move the history?"),
        (true, "Use the history that is there?"),
    ] {
        answer(&mut p, Got::Plan(Some(a_plan(there))));
        let Some(Cmd::Ask(d)) = p.commands().pop() else {
            panic!("no question");
        };
        assert_eq!(d.title, title);
        assert!(d.text.contains(single::DATA_DIR) && d.text.contains(r"D:\Data"));
        assert_eq!(there, !d.text.contains("3.1 GB"));
        assert!(there || d.text.contains("Recording pauses"));
        assert!(p.busy.is_empty());
        p.on_event(&Event::Answer {
            tag: d.tag,
            button: 1,
            checked: false,
        });
        assert_eq!(p.busy.drain(..).count(), 1);
        p.placing = None;
    }

    // The repair tells what may have happened.
    let mut p = placed(single::DATA_DIR, false, Some(Trouble::Rights));
    p.on_event(&Event::Action(Row::History.id(REPAIR)));
    assert!(
        p.commands().is_empty() && p.busy.len() == 1,
        "the rules are read first"
    );
    let id = p.busy.last().unwrap().0;
    let rules = (1..=8).map(|n| format!("app{n}.exe: priority High"));
    p.to.send(Got::Rules(rules.collect())).unwrap();
    assert!(p.on_reply(id, Reply::Done));
    let Some(Cmd::Ask(d)) = p.commands().pop() else {
        panic!("no question");
    };
    assert!(d.text.contains("could have read or changed the history"));
    assert!(
        d.text.contains("app4.exe: priority High\nand 4 more"),
        "{}",
        d.text
    );
    assert!(p.busy.is_empty());

    // While it moves: how far, a way back, and no clearing.
    let mut p = placed(single::DATA_DIR, false, None);
    let mut far = place::Progress {
        done: 1 << 30,
        total: 4 << 30,
        last: false,
    };
    place::pretend(Some(far));
    let ui = draw(&mut p, &t);
    assert_eq!(ui.get(Row::History.id(BAR)).unwrap().value, "25 %");
    assert_eq!(ui.get(Row::History.id(0)).unwrap().name, "Cancel the move");
    assert!(ui.get(Row::Clear.id(0)).is_none());
    assert_eq!(p.summary(Topic::History, &t), ("Moving, 25%".into(), false));
    far.last = true;
    place::pretend(Some(far));
    assert!(buttons(&mut p).is_empty());
    place::pretend(None);
    assert_eq!(buttons(&mut p), [0]);
}

fn typed(p: &mut Settings, text: &str) {
    p.find = TextBox::default();
    for c in text.chars() {
        p.find.on_event(&Event::Char(c));
    }
}

/// Every setting that the old panel had is at one place, usable, and found by its name.
#[test]
fn every_setting_is_there_and_found() {
    let (mut p, _rx) = lively(true);
    p.dumps = (2, 3_328_599_654);
    p.update = Some(Shown::Off);
    let t = light();
    let all: Vec<Row> = find::rows().collect();
    assert_eq!(all.len(), 28);
    for (i, row) in all.iter().enumerate() {
        assert!(!all[i + 1..].contains(row), "{row:?} twice");
        let name = p.words(*row, &t).1;
        typed(&mut p, name);
        let found = p.found(&p.find.text, &t);
        assert_eq!(found.first(), Some(row), "{name}");
        // The result leads there, and what can be done there is in reach.
        let ui = draw(&mut p, &t);
        assert!(ui.get(RESULT + *row as u32).is_some());
        p.act(RESULT + *row as u32);
        assert_eq!(p.topic, row.topic());
        assert_eq!(p.lit.map(|l| l.0), Some(*row));
        let ui = draw(&mut p, &t);
        let mine = |w: &&Widget| (row.id(0)..row.id(0x10)).contains(&w.id) && w.focusable();
        assert!(ui.widgets.iter().any(|w| mine(&w)), "{row:?}");
        // The light goes out by itself.
        (0..3).for_each(|_| _ = p.on_event(&Event::Tick));
        assert_eq!(p.lit, None);
        while p.back() {}
    }
    let mut keys: Vec<&str> = all.iter().flat_map(|r| keys_of(*r)).collect();
    keys.sort_unstable();
    let old = [
        "confirm_disable",
        "confirm_kill",
        "cpu_temp",
        "currency",
        "hotkey_pause",
        "hotkey_show",
        "keep_history",
        "language",
        "overload_full",
        "pause_rules",
        "price_kwh",
        "psu_efficiency",
        "tabs_hidden",
        "temp_max_cpu",
        "temp_max_disk",
        "temp_max_gpu",
        "temp_unit",
        "wall_watts",
    ];
    assert_eq!(keys, old);
}

#[test]
fn everyday_words_find_a_setting() {
    let (p, _rx) = lively(true);
    let t = light();
    for (text, row) in [
        ("dark", Row::Theme),
        ("dark mode", Row::Theme),
        ("colour", Row::Accent),
        ("hide", Row::Tabs),
        ("cold", Row::Limits),
        ("cold", Row::CpuTemp),
        ("too hot", Row::Limits),
        ("fahrenheit", Row::TempUnit),
        ("euro", Row::Price),
        ("\u{20ac}", Row::Price),
        ("MONEY", Row::Price),
        ("hotkey", Row::Shortcuts),
        ("ctrl+win", Row::Shortcuts),
        ("delete", Row::Clear),
        ("AI", Row::Ai),
        ("claude", Row::Ai),
        ("kill", Row::AskKill),
        ("autostart", Row::Start),
        ("quit", Row::Exit),
        ("version", Row::About),
        ("coffee", Row::Support),
        ("donate", Row::Support),
        ("move folder", Row::History),
        ("driver", Row::CpuTemp),
        ("language", Row::Language),
        ("deutsch", Row::Language),
        ("Espa\u{f1}ol", Row::Language),
    ] {
        assert!(
            p.found(text, &t).contains(&row),
            "{text}: {:?}",
            p.found(text, &t)
        );
    }
    // A word inside another one is no hit, and nothing typed finds nothing.
    assert_eq!(p.found("AI", &t), [Row::Ai]);
    for text in ["", "  ", "+", "xyz", "dark euro"] {
        assert!(p.found(text, &t).is_empty(), "{text}");
    }
}

#[test]
fn the_search_ignores_accents() {
    let (p, _rx) = lively(true);
    let t = light();
    for (language, with, without) in [
        (Lang::Spanish, "configuración", "configuracion"),
        (Lang::German, "löschen", "loschen"),
    ] {
        lang::within(language, || {
            let found = p.found(with, &t);
            assert!(!found.is_empty(), "{with}");
            assert_eq!(p.found(without, &t), found, "{without}");
        });
    }
}

/// The words that the search shows as examples, in the language they are shown in.
#[test]
fn the_search_works_in_every_language() {
    let (p, _rx) = lively(true);
    let t = light();
    for language in [Lang::English, Lang::German, Lang::Spanish, Lang::Long] {
        lang::within(language, || {
            let empty = lang::get("Search, for example \"dark\"");
            let quoted = |c: char| "\"\u{201c}\u{201d}\u{201e}\u{ab}\u{bb}".contains(c);
            let word = empty.split(quoted).nth(1).expect("a word in quotes");
            assert!(!p.found(word, &t).is_empty(), "{language:?}: {word}");
            // It names three things to look for.
            let nothing = lang::get("Try another word, such as color, price or delete.");
            let words = nothing.split(|c: char| !c.is_alphabetic());
            let long = words.filter(|w| w.chars().count() >= 4);
            let hits = long.filter(|w| !p.found(w, &t).is_empty()).count();
            assert!(hits >= 3, "{language:?}: {nothing}");
            // The English words and the name of a setting work too.
            assert!(p.found("dark", &t).contains(&Row::Theme), "{language:?}");
            assert!(p.found("Accent color", &t).contains(&Row::Accent));
            let name = p.words(Row::Language, &t).1;
            assert_eq!(p.found(name, &t).first(), Some(&Row::Language), "{name}");
        });
    }
}

#[test]
fn the_language_is_stored_and_read() {
    let (mut p, rx) = panel();
    let t = light();
    p.open_topic(Topic::Look, FIND);
    let chosen = |p: &mut Settings| {
        let ui = draw(p, &t);
        let radios = (0..4).map(|i| ui.get(Row::Language.id(MORE + i)).unwrap().clone());
        let on: Vec<_> = radios.filter(|w| w.selected).map(|w| w.name).collect();
        on.join(", ")
    };
    assert_eq!(chosen(&mut p), "Language: Like Windows");
    set(&p, lang::SETTING, "es");
    assert_eq!(chosen(&mut p), "Language: Espa\u{f1}ol");
    p.act(Row::Language.id(MORE + 2));
    assert_eq!(stored(&rx), [("language".into(), "de".into())]);
    assert_eq!(chosen(&mut p), "Language: Deutsch");
    // What is chosen already is not stored again.
    p.act(Row::Language.id(MORE + 2));
    assert!(stored(&rx).is_empty());
    p.act(Row::Language.id(MORE));
    assert_eq!(stored(&rx), [("language".into(), String::new())]);
}

#[test]
fn the_language_waits_for_what_is_under_way() {
    let (mut p, rx) = panel();
    let refused = |p: &mut Settings, why: &str| {
        p.act(Row::Language.id(MORE + 2));
        assert!(stored(&rx).is_empty(), "{why}");
        assert_eq!(p.notes, [(Row::Language, why.to_string())]);
    };
    place::pretend(Some(place::Progress {
        done: 1,
        total: 2,
        last: false,
    }));
    refused(&mut p, lang::get(dump::MOVING));
    place::pretend(None);
    *lock(&p.shared.cpu_temp) = pawnio::State::Working;
    refused(
        &mut p,
        "The driver is being set up. Try again when that is done.",
    );
    *lock(&p.shared.cpu_temp) = pawnio::State::Off;
    p.keep = Some(("30".into(), 'd'));
    refused(
        &mut p,
        "First apply how long history is kept, or put the old number back.",
    );
}

#[test]
fn a_topic_says_how_it_is_set() {
    let (mut p, _rx) = lively(true);
    let t = light();
    let says = |p: &Settings, topic, text: &str| {
        assert_eq!(p.summary(topic, &t), (text.to_string(), false));
    };
    says(&p, Topic::Look, "Like Windows, teal");
    set(&p, "tabs_hidden", "net,power");
    says(&p, Topic::Look, "Like Windows, teal, 6 of 8 tabs");
    assert_eq!(
        p.summary(Topic::Look, &contrast()).0,
        "Windows' contrast colors, 6 of 8 tabs"
    );

    says(&p, Topic::Heat, "CPU temperature is off");
    set(&p, "cpu_temp", "1");
    says(&p, Topic::Heat, "No warnings");
    set(&p, "temp_max_disk", "55");
    says(&p, Topic::Heat, "Warns when a disk is above 55 \u{b0}C");
    set(&p, "temp_max_cpu", "90");
    says(&p, Topic::Heat, "Warns about the CPU and a disk");
    set(&p, "temp_max_gpu", "85");
    says(&p, Topic::Heat, "Warns about CPU, GPU and disks");
    set(&p, "temp_max_gpu", "300"); // no limit: see `slow.rs`
    says(&p, Topic::Heat, "Warns about the CPU and a disk");

    says(&p, Topic::Power, "No electricity price yet");
    for (price, sign, text) in [
        ("0.3", "", "\u{20ac}0.30 per kWh"),
        ("0.305", "kr", "kr 0.305 per kWh"),
        ("4.63", "$", "$4.63 per kWh"),
    ] {
        set(&p, "price_kwh", price);
        set(&p, "currency", sign);
        says(&p, Topic::Power, text);
    }

    says(&p, Topic::History, "3.0 MB on drive Z");
    p.size = None;
    says(&p, Topic::History, "Kept on drive Z");
    let bad = placed(r"E:\Task Control", false, Some(Trouble::Missing));
    let nothing = "Not recording. See why";
    assert_eq!(bad.summary(Topic::History, &t), (nothing.into(), true));

    says(&p, Topic::Start, "Starts with Windows\nCtrl+Win+A opens it");
    p.logon = Some(Ok(false));
    says(
        &p,
        Topic::Start,
        "Starts when you open it\nCtrl+Win+A opens it",
    );
    p.logon = Some(Err("Not ours".into()));
    says(&p, Topic::Start, "Installed\nCtrl+Win+A opens it");
    p.installed = false;
    says(&p, Topic::Start, "Not installed yet\nCtrl+Win+A opens it");

    says(
        &p,
        Topic::Safety,
        "Asks first, before ending or disabling an app",
    );
    set(&p, "confirm_disable", "0");
    says(&p, Topic::Safety, "Asks before ending an app");
    set(&p, "confirm_kill", "0");
    says(&p, Topic::Safety, "Does not ask first");
    set(&p, "confirm_disable", "1");
    says(&p, Topic::Safety, "Asks before disabling an app");
}

#[test]
fn the_first_steps_go_when_they_are_done_or_put_away() {
    let rows = |p: &Settings| p.steps().iter().map(|s| s.0).collect::<Vec<_>>();
    let (mut p, _rx) = lively(false);
    assert_eq!(rows(&p), [Row::Start, Row::CpuTemp]);
    // Its button asks as the setting itself does, and says what is going on.
    let ui = draw(&mut p, &light());
    assert_eq!(
        ui.get(STEP_DO + Row::Start as u32).unwrap().action,
        Row::Start.id(0)
    );
    p.agreed(Row::Start as u32);
    let ui = draw(&mut p, &light());
    let now = ui.get(STEP_DO + Row::Start as u32).unwrap();
    assert_eq!(
        (now.role, now.name.as_str()),
        (Role::Text, "Installing\u{2026}")
    );
    // What went wrong is said here too.
    p.busy.clear();
    p.note(Row::Start, "Task Control was not installed.");
    let ui = draw(&mut p, &light());
    let said = &ui.get(STEP + Row::Start as u32).unwrap().name;
    assert!(said.contains("was not installed"), "{said}");

    let (mut p, _rx2) = lively(true);
    assert_eq!(rows(&p), [Row::CpuTemp, Row::Taskmgr]);
    p.redirect = Some(Redirect::Other);
    assert_eq!(rows(&p), [Row::CpuTemp]);
    // No driver for this processor: nothing to do.
    *lock(&p.shared.cpu_temp) = pawnio::State::Unsupported;
    assert!(rows(&p).is_empty());
    *lock(&p.shared.cpu_temp) = pawnio::State::Off;
    set(&p, "cpu_temp", "1");
    assert!(rows(&p).is_empty());
    let ui = draw(&mut p, &light());
    assert!(ui.get(STEPS).is_none());

    let (mut p, rx) = lively(false);
    p.act(STEPS_CLOSE);
    assert_eq!(stored(&rx), [(STEPS_KEY.into(), "0".into())]);
    assert!(rows(&p).is_empty());
}

#[test]
fn a_price_says_what_it_means() {
    let (mut p, _rx) = lively(true);
    assert_eq!(p.example().0, "What does this PC cost?");
    // While it is typed.
    p.on_event(&Event::Focus(Some(Row::Price.id(0))));
    "0,50".chars().for_each(|c| _ = p.on_event(&Event::Char(c)));
    p.hour = Some((7_200_000, 3600)); // 200 W
    let (hour, month) = p.example();
    assert_eq!(hour, "At this price the last hour cost about \u{20ac}0.10.");
    assert_eq!(
        month,
        "On for 8 hours a day, that is about \u{20ac}24.00 a month."
    );
    // Ten minutes are no hour, but say as much.
    p.hour = Some((1_200_000, 600));
    assert_eq!(
        p.example().0,
        "At this price an hour like now costs about \u{20ac}0.10."
    );
    p.hour = None;
    let (hour, _) = p.example();
    assert_eq!(
        hour,
        "A PC that takes 100 W costs about \u{20ac}0.05 an hour."
    );

    // It is asked for once, when the topic opens, and never while another one is open.
    let (mut p, rx) = lively(true);
    p.open_topic(Topic::Look, FIND);
    assert!(rx.try_recv().is_err());
    p.open_topic(Topic::Power, FIND);
    p.back();
    p.open_topic(Topic::Power, FIND);
    (0..100).for_each(|_| _ = p.on_event(&Event::Tick));
    assert_eq!(rx.try_iter().count(), 1);
    let costs = crate::sensors::split::Costs {
        total: 5,
        secs: 3600,
        ..Default::default()
    };
    assert!(p.on_reply(p.hour_asked.unwrap(), Reply::Costs(costs)));
    assert_eq!(p.hour, Some((5, 3600)));
}

/// Without a graphics card there is nothing to warn of, unless there is a limit from before.
#[test]
fn no_scale_for_a_missing_graphics_card() {
    let (mut p, _rx) = lively(true);
    p.open_topic(Topic::Heat, FIND);
    let gpu = Row::Limits.id(SLIDE + 1);
    assert!(draw(&mut p, &light()).get(gpu).is_some());
    lock(&p.shared.live)
        .details
        .devices
        .retain(|d| d.kind != crate::recorder::DEV_GPU);
    assert!(draw(&mut p, &light()).get(gpu).is_none());
    set(&p, "temp_max_gpu", "80");
    assert!(draw(&mut p, &light()).get(gpu).is_some());
}

/// The start page and the usual topics need no scrolling in the usual window.
#[test]
fn the_usual_window_shows_all_of_it() {
    const ROOM: f32 = 959.0 - 44.0 - 60.0;
    for installed in [false, true] {
        let (mut p, _rx) = lively(installed);
        draw(&mut p, &light());
        assert!(p.height() < ROOM, "{}", p.height());
        for topic in Topic::ALL {
            p.open_topic(topic, FIND);
            draw(&mut p, &light());
            assert!(p.height() < ROOM, "{topic:?}: {}", p.height());
        }
    }
}

/// Everything that is worth a look at once: believable values, nothing done yet.
fn lively(installed: bool) -> (Settings, Receiver<WriterMsg>) {
    use crate::ui::monitor::tests::warm_disks;
    let mut shared = crate::ui::gallery::desk(true);
    Arc::get_mut(&mut shared).unwrap().data_dir = Some(out_dir());
    warm_disks(&shared);

    let (tx, rx) = channel();
    let _ = shared.writer.set(tx);
    let place = Place {
        dir: r"Z:\Data\Task Control".into(),
        given: false,
        standard: false,
        trouble: None,
    };
    let _ = shared.place.set(place);
    let mut p = Settings::new(&shared, installed);
    p.size = Some(Some(3 << 20));
    p.redirect = Some(match installed {
        true => Redirect::Off,
        false => Redirect::NotInstalled,
    });
    p.logon = installed.then_some(Ok(true));
    p.sign = "\u{20ac}".into();
    p.hour = Some((2_900_000, 3600));
    (p, rx)
}

/// The panel in its frame, as high as it is or `h`.
fn shot(name: &str, p: &mut Settings, w: f32, h: Option<f32>, zoom: u32, t: &Theme, ui: &mut Ui) {
    let s = zoom as f32 / 100.0;
    draw_in(p, w, 100, t, ui);
    let h = h.unwrap_or(p.height() + 60.0);
    let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
    g.begin(t.panel);
    let title = p.title();
    let at = rect(15.0, 20.0, 20.0, 20.0);
    match title.icon {
        TitleIcon::Back(_) => g.icon("alt_arrow_left", at, t.text),
        TitleIcon::Icon(name) => g.icon(name, at, t.text),
        _ => {}
    }
    let at = rect(46.0, 0.0, 300.0, 60.0);
    g.text(&title.text, at, font(16, 700), t.text, Align::Left);
    g.icon("close", rect(w - 41.0, 21.0, 18.0, 18.0), t.text);
    g.line((0.0, 59.5), (w, 59.5), rule(t), 1.0, false);
    ui.begin();
    p.draw(&mut g, ui, rect(16.0, 60.0, w - 32.0, h - 60.0), t);
    assert!(!g.end());
    let path = out_dir().join(format!("settings-{name}.bmp"));
    g.save_bmp(&path);
    println!("{}", path.display());
}

fn contrast() -> Theme {
    let mut contrast = resolve(Mode::Dark, Accent::Teal);
    window::contrast_theme(&mut contrast, |i| {
        use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOWTEXT};
        Color(match i {
            COLOR_WINDOWTEXT => 0xFFFF_FFFF,
            COLOR_HIGHLIGHT => 0xFF1A_EBFF,
            _ => 0xFF00_0000,
        })
    });
    contrast
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn settings_visual() {
    let dark = resolve(Mode::Dark, Accent::Teal);
    for (name, t) in [("dark", dark), ("light", light()), ("contrast", contrast())] {
        for (size, w, zoom) in [("", 500.0, 100), ("small-", 432.0, 150)] {
            let save = |what: &str, p: &mut Settings, ui: &mut Ui| {
                shot(&format!("{name}-{size}{what}"), p, w, None, zoom, &t, ui);
            };
            let mut ui = Ui::default();
            // As it is for somebody new.
            save("new", &mut lively(false).0, &mut ui);
            let (mut p, _rx) = lively(true);
            save("start", &mut p, &mut ui);
            ui.hot = Some(TOPIC);
            set(&p, STEPS_KEY, "0");
            set(&p, "temp_max_cpu", "90");
            set(&p, "price_kwh", "0.31");
            save("calm", &mut p, &mut ui);
            ui.hot = None;
            for topic in Topic::ALL {
                p.open_topic(topic, FIND);
                save(&format!("topic{}", topic as u32), &mut p, &mut ui);
            }
            // The other states.
            set(&p, "tabs_hidden", "disk,net,power");
            set(&p, "temp_unit", "f");
            set(&p, "cpu_temp", "1");
            set(&p, "temp_max_disk", "55");
            set(&p, "wall_watts", "185");
            p.note(Row::Supply, "Enter a whole number from 50 to 100.");
            p.hour = None;
            p.dumps = (2, 3_328_599_654);
            p.redirect = Some(Redirect::Other);
            p.logon = Some(Ok(false));
            p.waits = Some(1);
            p.lit = Some((Row::Limits, 2));
            for topic in Topic::ALL {
                p.open_topic(topic, FIND);
                save(&format!("other{}", topic as u32), &mut p, &mut ui);
            }
            p.waits = None;
            set(&p, db::KEEP, "6m");
            p.open_topic(Topic::History, FIND);
            save("keep", &mut p, &mut ui);
            p.keep = Some(("30".into(), 'd'));
            save("keep-new", &mut p, &mut ui);
            p.keep = None;
            p.back();
            save("later", &mut p, &mut ui);
            for text in ["hot", "delete", "xyz"] {
                p.find = TextBox::default();
                for c in text.chars() {
                    p.find.on_event(&Event::Char(c));
                }
                save(&format!("find-{text}"), &mut p, &mut ui);
            }
        }
    }
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn language_visual() {
    let dark = resolve(Mode::Dark, Accent::Teal);
    for (name, t) in [("dark", dark), ("light", light())] {
        for (size, w, zoom) in [("", 500.0, 100), ("small-", 432.0, 150)] {
            let (mut p, _rx) = lively(true);
            p.open_topic(Topic::Look, FIND);
            let name = format!("{name}-{size}language");
            shot(&name, &mut p, w, None, zoom, &t, &mut Ui::default());
        }
    }
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn place_visual() {
    let long = r"D:\Games and other large things\Data of programs that do not belong on C\2026\Task Control";
    let t = resolve(Mode::Dark, Accent::Teal);
    let save = |what: &str, p: &mut Settings| {
        shot(
            &format!("place-{what}"),
            p,
            500.0,
            None,
            100,
            &t,
            &mut Ui::default(),
        );
    };
    let mut p = placed(long, false, None);
    p.note(
        Row::History,
        "The history has moved, and recording goes on.",
    );
    save("moved", &mut p);
    let mut p = placed(single::DATA_DIR, false, None);
    p.placing = Some((1, "Choosing\u{2026}"));
    p.size = None;
    save("choosing", &mut p);
    place::pretend(Some(place::Progress {
        done: 1_288_490_188,
        total: 3_328_599_654,
        last: false,
    }));
    save("moving", &mut placed(single::DATA_DIR, false, None));
    place::pretend(None);
    save("given", &mut placed(r"D:\test", true, None));
    let e = r"E:\Task Control";
    save("missing", &mut placed(e, false, Some(Trouble::Missing)));
    let mut p = placed(single::DATA_DIR, false, Some(Trouble::Rights));
    save("rights", &mut p);
    p.back();
    save("rights-start", &mut p);
}
