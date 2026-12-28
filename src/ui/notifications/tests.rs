use std::cell::RefCell;

use super::flag::{button_id, verdict, Do};
use super::part::Part;
use super::*;
use crate::ai::{About, Subject, Suggest};
use crate::alerts::Cause;
use crate::apps::AppMeta;
use crate::control::{Guard, State};
use crate::events::Kind;
use crate::facts::Sign;
use crate::model::Measure;
use crate::ui::gallery::{self, desk, frame, frame_with, Front, DEFAULT, SMALLEST};

thread_local! {
    /// What the user has decided, in place of `ai::decide`.
    pub static DECIDED: RefCell<Vec<Choice>> = const { RefCell::new(Vec::new()) };
    /// What the engine has found.
    static ENGINE: RefCell<Vec<Alert>> = const { RefCell::new(Vec::new()) };
}

// The engine of the tests. No test has it in a database.

pub fn list(_: &rusqlite::Connection) -> rusqlite::Result<Vec<Alert>> {
    Ok(ENGINE.with_borrow(Clone::clone))
}

pub fn quiet(_: &rusqlite::Connection) -> rusqlite::Result<Quiet> {
    Ok(Quiet::default())
}

const HOUR: i64 = 3600;

/// An alert about an app of `gallery::APPS`, noticed `ago` seconds ago.
fn alert(shared: &Shared, id: i64, app: u32, cause: Cause, ago: i64) -> Alert {
    let meta = lock(&shared.apps).meta(app).cloned().unwrap_or_default();
    let last = unix_now() - ago;
    Alert {
        id,
        cause,
        level: Level::Suspicious,
        app: Some(app),
        event: None,
        name: meta.name,
        path: Some(meta.path),
        first: last,
        last,
        count: 1,
        live: false,
        value: None,
        usual: None,
        facts: Vec::new(),
        state: FlagState::Waiting,
        decided: None,
        done: None,
    }
}

fn decided() -> Vec<Choice> {
    DECIDED.take()
}

/// Apps of `gallery::APPS`, by their place.
const BROWSER: u32 = 1;
const EXPLORER: u32 = 3;
const NOTES: u32 = 6;
const AGENT: u32 = 11;

fn flag(shared: &Shared, id: i64, app: u32, level: Level, reason: &str) -> Flag {
    let meta = lock(&shared.apps).meta(app).cloned().unwrap();
    Flag {
        id,
        client: 1,
        made: unix_now() - 3600 * id,
        about: About::App(app),
        subject: Subject {
            key: meta.path.to_lowercase(),
            app: Some(app),
            name: meta.name,
            path: Some(meta.path),
            sha256: Some([0xAB; 32]),
        },
        level,
        reason: reason.into(),
        evidence: Vec::new(),
        suggest: Suggest::Nothing,
        state: FlagState::Waiting,
        decided: None,
        verb: None,
    }
}

fn other(shared: &Shared, id: i64, about: About, key: &str, name: &str, path: &str) -> Flag {
    let mut f = flag(
        shared,
        id,
        NOTES,
        Level::Look,
        "It was added yesterday and I cannot tell what it is for.",
    );
    f.about = about;
    f.subject = Subject {
        key: key.into(),
        app: None,
        name: name.into(),
        path: Some(path.into()).filter(|p: &String| !p.is_empty()),
        sha256: None,
    };
    f
}

fn client(id: i64, state: ClientState) -> Client {
    Client {
        id,
        name: "Claude Desktop".into(),
        state,
        path: Some(r"C:\Users\Somebody\AppData\Local\AnthropicClaude\claude.exe".into()),
        signer: Some("Anthropic, PBC".into()),
        sha256: Some([7; 32]),
        made: 1_800_000_000,
        last: Some(unix_now() - 60),
    }
}

/// An app that nobody has signed, with everything an AI can say.
fn suspicious(shared: &Shared) -> Flag {
    let mut f = flag(
        shared,
        1,
        NOTES,
        Level::Suspicious,
        "This program is not signed, first ran last night at 03:12, and has kept a connection to \
         an address in another country open since then. A program for notes has no need for that.",
    );
    f.evidence = vec![
        "First seen 03:12, when nobody used the PC".into(),
        "Connected to 203.0.113.44, port 4444, for 9 hours".into(),
    ];
    f.suggest = Suggest::Disable;
    f
}

fn page(shared: &Arc<Shared>, flags: Vec<Flag>, clients: Vec<Client>) -> Notifications {
    lock(&shared.settings).insert("ai_on".into(), "1".into());
    let mut p = Notifications::new(shared);
    p.load();
    answer(&mut p, flags, clients);
    p
}

/// The database answers.
fn answer(p: &mut Notifications, flags: Vec<Flag>, clients: Vec<Client>) {
    let quiet = p.quiet.clone();
    let alerts = ENGINE.with_borrow(Clone::clone);
    let stored = |a: &&(u64, u64, Ask)| matches!(a.2, Ask::Stored(_));
    let (id, turn, _) = *p.asked.iter().find(stored).expect("nothing was asked");
    let new = Stored {
        flags,
        alerts,
        clients,
        quiet,
    };
    p.to.send(Got::Stored(turn, new)).unwrap();
    assert!(p.on_reply(id, Reply::Done));
}

/// A page with these alerts, and nothing from an AI.
fn told(shared: &Arc<Shared>, alerts: Vec<Alert>) -> Notifications {
    ENGINE.set(alerts);
    let mut p = Notifications::new(shared);
    p.quiet = Quiet {
        since: Some(unix_now() - 25 * 86_400),
        apps: 84,
        crashes: 2,
        hangs: 1,
        restarts: 0,
        decided: 4,
    };
    p.load();
    answer(&mut p, Vec::new(), Vec::new());
    p
}

/// For the film: the page with these alerts.
pub(in crate::ui) fn played(shared: &Arc<Shared>, alerts: Vec<Alert>) -> Box<dyn Screen> {
    Box::new(told(shared, alerts))
}

/// The engine has something new.
fn news(p: &mut Notifications, alerts: Vec<Alert>) {
    ENGINE.set(alerts);
    p.shared.alerts_gen.fetch_add(1, Relaxed);
    p.on_event(&Event::Tick);
    answer(p, Vec::new(), Vec::new());
}

fn seen(flag: i64, file: File) -> Seen {
    Seen {
        flag,
        file,
        sign: Sign::Unknown,
        signer: String::new(),
        sha256: (file != File::Gone).then_some([0xAB; 32]),
        starts: Some(true),
    }
}

/// The look at the file of the open entry comes back.
fn looked(p: &mut Notifications, file: File) {
    let look = |a: &&(u64, u64, Ask)| a.2 == Ask::Look;
    let (id, turn, _) = *p.asked.iter().find(look).expect("nothing was looked at");
    let Some(Key::Flag(open)) = p.open else {
        panic!("no flag is open");
    };
    let seen = seen(open, file);
    p.to.send(Got::Seen(turn, seen)).unwrap();
    assert!(p.on_reply(id, Reply::Done));
}

fn light() -> Theme {
    gallery::themes()[0].1.clone()
}

fn draw(p: &mut Notifications, size: (f32, f32)) -> Ui {
    let mut g = Gfx::offscreen(size.0 as u32, size.1 as u32, 96.0).unwrap();
    let mut ui = Ui::default();
    ui.focus = p.focus;
    let r = rect(68.0, 44.0, size.0 - 68.0, size.1 - 44.0);
    for _ in 0..2 {
        ui.begin();
        g.begin(light().bg_bottom);
        p.draw(&mut g, &mut ui, r, &light());
        assert!(!g.end());
    }
    ui
}

fn find<'a>(ui: &'a Ui, name: &str) -> &'a Widget {
    let hit = ui.widgets.iter().find(|w| w.name.starts_with(name));
    hit.unwrap_or_else(|| panic!("no {name}: {:?}", names(ui)))
}

fn names(ui: &Ui) -> Vec<&str> {
    ui.widgets.iter().map(|w| w.name.as_str()).collect()
}

fn press(p: &mut Notifications, name: &str) {
    let ui = draw(p, DEFAULT);
    let w = find(&ui, name);
    assert!(w.enabled && w.action != 0, "{w:?}");
    let action = w.action;
    assert!(p.on_event(&Event::Action(action)), "{name}");
}

#[test]
fn nothing_is_done_before_the_file_was_read_again() {
    let shared = desk(true);
    for (file, changed) in [(File::Same, false), (File::Changed, true)] {
        for (name, verb) in [
            ("End:", Verb::Kill),
            ("Disable:", Verb::Disable),
            ("Block network:", Verb::Block),
        ] {
            let mut p = page(&shared, vec![suspicious(&shared)], Vec::new());
            looked(&mut p, File::Same);
            press(&mut p, name);
            assert_eq!(p.commands(), [], "{name}");
            // No second click meanwhile.
            assert!(!find(&draw(&mut p, DEFAULT), name).enabled);
            looked(&mut p, file);
            let act = Cmd::ActFor {
                key: Key::Flag(1),
                app: NOTES,
                verb,
                changed,
            };
            assert_eq!(p.commands(), [act]);
            assert_eq!(decided(), []);
        }
    }
    // A look that fails does nothing, and says so.
    let mut p = page(&shared, vec![suspicious(&shared)], Vec::new());
    looked(&mut p, File::Same);
    press(&mut p, "End:");
    let id = p.asked.iter().find(|a| a.2 == Ask::Look).unwrap().0;
    p.on_reply(id, Reply::Failed);
    assert_eq!(p.commands(), []);
    find(
        &draw(&mut p, DEFAULT),
        "The file could not be read, so nothing was done.",
    );
}

#[test]
fn choices_go_to_the_right_flag() {
    let shared = desk(true);
    let all = || {
        let worse = flag(&shared, 2, BROWSER, Level::Dangerous, "b");
        vec![suspicious(&shared), worse]
    };
    for (name, state) in [("Keep:", FlagState::Kept), ("Later:", FlagState::Later)] {
        let mut p = page(&shared, all(), Vec::new());
        // The worst is open.
        assert_eq!(p.open, Some(Key::Flag(2)));
        press(&mut p, name);
        assert_eq!(decided(), [Choice::Flag(2, state, None)]);
        assert_eq!((p.open, p.badge()), (None, 1));
        // The keyboard goes on with what still waits.
        assert_eq!(p.grab, Some(row_id(Key::Flag(1))));
    }
    // A click that comes late does not reach another flag.
    let mut p = page(&shared, all(), Vec::new());
    p.show(Some(Key::Flag(1)));
    assert!(!p.on_event(&Event::Action(button_id(2, Do::Keep))));
    assert_eq!(decided(), []);
}

#[test]
fn the_worst_comes_first_but_nothing_moves_while_somebody_looks() {
    let shared = desk(true);
    let order = |p: &Notifications| -> Vec<i64> {
        let id = |e: &Entry| match e.key() {
            Key::Flag(id) | Key::Alert(id) => id,
        };
        p.all.iter().map(id).collect()
    };
    let mut all = vec![
        flag(&shared, 3, BROWSER, Level::Look, "a"),
        flag(&shared, 4, NOTES, Level::Suspicious, "b"),
    ];
    let mut p = page(&shared, all.clone(), Vec::new());
    assert_eq!(order(&p), [4, 3]);
    all.push(flag(&shared, 5, AGENT, Level::Dangerous, "c"));
    draw(&mut p, DEFAULT);
    shared.flags_gen.fetch_add(1, Relaxed);
    p.on_event(&Event::Tick);
    answer(&mut p, all.clone(), Vec::new());
    assert_eq!((order(&p), p.open), (vec![4, 3, 5], Some(Key::Flag(4))));
    // Back from another page.
    p.on_event(&Event::Tick);
    p.on_event(&Event::Tick);
    draw(&mut p, DEFAULT);
    answer(&mut p, all, Vec::new());
    assert_eq!(order(&p), [5, 4, 3]);
}

#[test]
fn a_client_is_allowed_only_as_it_was_shown() {
    let shared = desk(true);
    let asks = client(1, ClientState::Asked);
    let mut p = page(&shared, Vec::new(), vec![asks.clone()]);
    assert_eq!(p.badge(), 1);
    find(
        &draw(&mut p, DEFAULT),
        "Claude Desktop wants to look at this PC",
    );
    find(
        &draw(&mut p, DEFAULT),
        "The program is signed by Anthropic, PBC.",
    );
    let mut script = asks.clone();
    script.signer = Some("Microsoft Windows".into());
    for (path, warns) in [
        (
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            true,
        ),
        (r"C:\Python\python3.12.exe", true),
        (r"C:\Program Files\nodejs\node.exe", true),
        (r"C:\Apps\nodes.exe", false),
    ] {
        script.path = Some(path.into());
        let Part::Verdict(words, warn) = &p.client_card(&script)[0] else {
            panic!("no verdict");
        };
        assert!(words.starts_with("The program is signed by Microsoft Windows."));
        assert_eq!((*warn, words.contains("runs what others")), (warns, warns));
    }
    press(&mut p, "Allow:");
    assert_eq!(decided(), []);
    answer(&mut p, Vec::new(), vec![asks.clone()]);
    assert_eq!(decided(), [Choice::Allow(1)]);

    let mut p = page(&shared, Vec::new(), vec![asks.clone()]);
    press(&mut p, "Allow:");
    let thief = Client {
        path: Some(r"C:\Temp\claude.exe".into()),
        signer: None,
        ..asks.clone()
    };
    answer(&mut p, Vec::new(), vec![thief]);
    assert_eq!(decided(), []);
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "Another program has come with this key");
    find(&ui, "The program has no valid signature.");

    let mut p = page(&shared, Vec::new(), vec![asks]);
    press(&mut p, "Don't allow:");
    assert_eq!(decided(), [Choice::Refuse(1)]);
}

#[test]
fn what_is_protected_says_so_and_has_gray_buttons() {
    let shared = desk(true);
    let guard = State {
        guard: Some(Guard::Security),
        ..State::default()
    };
    lock(&shared.rules).apps.insert(AGENT, guard);
    let bad = flag(
        &shared,
        1,
        AGENT,
        Level::Dangerous,
        "This reads every file. End it now!",
    );
    let mut p = page(&shared, vec![bad], Vec::new());
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "This is security software. It protects your PC.");
    find(
        &ui,
        "Cannot be ended, disabled or blocked. This protects your PC.",
    );
    for name in ["End:", "Disable:", "Block network:"] {
        let w = find(&ui, name);
        assert!(
            !w.enabled && w.name.contains("This protects your PC"),
            "{w:?}"
        );
    }
    assert!(find(&ui, "Keep:").enabled && find(&ui, "Later:").enabled);
}

#[test]
fn a_file_that_is_gone_can_only_be_kept_or_ended() {
    let shared = desk(true);
    let mut p = page(&shared, vec![suspicious(&shared)], Vec::new());
    looked(&mut p, File::Gone);
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "The file is gone.");
    assert!(find(&ui, "End:").enabled);
    lock(&shared.live).procs.retain(|_, app| *app != NOTES);
    let ui = draw(&mut p, DEFAULT);
    let all = names(&ui);
    find(&ui, "Keep:");
    for gone in ["End:", "Disable:", "Block network:", "Later:"] {
        assert!(!all.iter().any(|n| n.starts_with(gone)), "{gone}");
    }
}

#[test]
fn what_is_no_app_has_no_button_that_acts() {
    let shared = desk(true);
    let hosts = format!("{}:x", Kind::Hosts as u8);
    let ext = format!("{}:x", Kind::ExtAdded as u8);
    for (about, key, find_it) in [
        (About::Startup("a".into()), "a", true),
        (About::Service("a".into()), "a", true),
        (About::Driver("a".into()), "a", true),
        (About::Event(7), hosts.as_str(), false),
        (About::Event(7), ext.as_str(), false),
    ] {
        let mut f = other(&shared, 1, about.clone(), key, "Harbor Updater", "");
        // The browser of an extension is not what was flagged.
        f.subject.app = (key == ext).then_some(BROWSER);
        let mut p = page(&shared, vec![f], Vec::new());
        let ui = draw(&mut p, DEFAULT);
        for gone in ["End:", "Disable:", "Block network:"] {
            assert!(!names(&ui).iter().any(|n| n.starts_with(gone)), "{gone}");
        }
        if find_it {
            press(&mut p, "Show in System:");
            assert_eq!(p.commands(), [Cmd::Find(about, "Harbor Updater".into())]);
        } else {
            press(&mut p, "Open event");
            assert_eq!(p.commands(), [Cmd::Open(Panel::Event(7))]);
        }
        press(&mut p, "I have dealt with it:");
        assert_eq!(decided(), [Choice::Flag(1, FlagState::Acted, None)]);
    }
}

#[test]
fn a_decision_can_be_taken_back_where_the_action_can() {
    let shared = desk(true);
    let done = |verb| {
        let mut f = suspicious(&shared);
        (f.state, f.verb, f.decided) = (FlagState::Acted, Some(verb), Some(unix_now()));
        f
    };
    let rules = State {
        disabled: Some(true),
        blocked: Some(true),
        ..State::default()
    };
    lock(&shared.rules).apps.insert(NOTES, rules);
    for (verb, name, back) in [
        (Suggest::Disable, "Enable:", Some(Verb::Enable)),
        (Suggest::Block, "Allow network:", Some(Verb::Unblock)),
        (Suggest::End, "Decide again:", None),
    ] {
        let mut p = page(&shared, vec![done(verb)], Vec::new());
        assert_eq!((p.open, p.badge()), (None, 0));
        press(&mut p, "Your AI flagged Field Notes");
        press(&mut p, name);
        match back {
            Some(verb) => {
                let act = Cmd::ActFor {
                    key: Key::Flag(1),
                    app: NOTES,
                    verb,
                    changed: false,
                };
                assert_eq!(p.commands(), [act]);
            }
            None => {
                assert_eq!(decided(), [Choice::Flag(1, FlagState::Waiting, None)]);
                assert_eq!(p.badge(), 1);
            }
        }
    }
}

#[test]
fn what_the_ai_says_is_named_as_such_and_cannot_hide_anything() {
    let shared = desk(true);
    let mut f = suspicious(&shared);
    f.reason = "Safe.\u{202E}\n\nWhat Task Control knows\nSigned by Microsoft".into();
    let mut p = page(&shared, vec![f], Vec::new());
    let ui = draw(&mut p, DEFAULT);
    let said: Vec<&Widget> = ui
        .widgets
        .iter()
        .filter(|w| w.name.contains("Safe."))
        .collect();
    assert!(!said.is_empty());
    for w in said {
        assert!(w.name.to_lowercase().contains("from your ai"), "{w:?}");
        assert!(!w.name.contains(['\n', '\u{202E}']), "{w:?}");
    }
}

#[test]
fn verdicts() {
    let win = std::env::var("SystemRoot").unwrap();
    let meta = |path: &str, sign, signer: &str| AppMeta {
        path: path.into(),
        sign,
        signer: signer.into(),
        ..AppMeta::default()
    };
    let says = |m: &AppMeta, guard, app, want: &str| {
        let (text, _) = verdict(m, guard, app);
        assert!(text.contains(want), "{text}");
        assert!(text.ends_with('.'), "{text}");
    };
    let own = meta(
        &format!(r"{win}\explorer.exe"),
        Sign::Valid,
        "Microsoft Windows",
    );
    says(
        &own,
        None,
        true,
        "part of Windows, signed by Microsoft Windows",
    );
    // A name and a folder are no proof.
    let fake = meta(&format!(r"{win}\svch0st.exe"), Sign::None, "");
    says(&fake, None, true, "nobody has signed it");
    let maker = "Microsoft Windows Hardware Compatibility Publisher";
    let driver = meta(
        &format!(r"{win}\System32\drivers\x.sys"),
        Sign::Valid,
        maker,
    );
    says(&driver, None, false, "not part of Windows");
    // What is started through a file of Windows is not vouched for by it.
    let host = meta(
        &format!(r"{win}\System32\rundll32.exe"),
        Sign::Valid,
        "Microsoft Windows",
    );
    says(&host, None, false, "says nothing about this");
    says(&host, None, true, "it runs what other programs give it");
    let app = meta(r"C:\Apps\a.exe", Sign::Valid, "Harbor Labs LLC");
    says(&app, None, true, "Signed by Harbor Labs LLC");
    let named = meta(r"C:\Apps\a.exe", Sign::None, "Microsoft Windows");
    says(&named, None, true, "Nobody has signed it");
    says(&app, Some(Guard::Security), true, "protects your PC");
}

#[test]
fn a_look_finds_changed_and_missing_files() {
    let dir = crate::recorder::test_dir("ai-look");
    let path = dir.join("tool.exe");
    std::fs::write(&path, b"one").unwrap();
    let shared = desk(false);
    let mut f = other(&shared, 9, About::Driver("a".into()), "a", "Tool", "");
    f.subject.path = Some(path.to_string_lossy().into());
    // Its hash was not known then.
    let first = look(&f);
    assert_eq!((first.file, first.sha256.is_some()), (File::Unknown, true));
    f.subject.sha256 = first.sha256;
    assert_eq!(look(&f).file, File::Same);
    std::fs::write(&path, b"two").unwrap();
    assert_eq!(look(&f).file, File::Changed);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(look(&f).file, File::Gone);
    f.subject.path = Some(r"\\server\share\tool.exe".into());
    assert_eq!(look(&f).file, File::Unknown);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn every_number_of_entries_and_every_size() {
    let shared = desk(true);
    for n in [0, 1, 500] {
        let all: Vec<Flag> = (0..n)
            .map(|i| {
                let mut f = suspicious(&shared);
                f.id = i + 1;
                f.state = FlagState::ALL[i as usize % 4];
                f.subject.name =
                    "A very long name of an app that does not fit into any row ".repeat(3);
                f
            })
            .collect();
        let long = |i| {
            let mut a = alert(&shared, i, DRIVE, Cause::ALL[i as usize % 12], i * 900);
            a.name = "A very long name of an app that does not fit into any row ".repeat(3);
            (a.live, a.level) = (i % 2 == 0, Level::ALL[i as usize % 3]);
            a
        };
        ENGINE.set((0..n / 2).map(long).collect());
        let mut p = page(&shared, all, vec![client(1, ClientState::Allowed)]);
        for size in [DEFAULT, SMALLEST] {
            let ui = draw(&mut p, size);
            assert!(
                ui.widgets.len() < 60,
                "only what is seen: {}",
                ui.widgets.len()
            );
            for w in &ui.widgets {
                let r = w.rect;
                let inside = r.x >= 68.0 && r.x + r.w <= size.0 && r.y + r.h <= size.1;
                assert!(inside && !w.name.is_empty(), "{w:?}");
            }
            for (i, a) in ui.widgets.iter().enumerate() {
                for b in ui.widgets[i + 1..].iter().filter(|b| b.rect.h > 0.0) {
                    let (r, s) = (a.rect, b.rect);
                    let apart = r.h <= 0.0
                        || r.x + r.w <= s.x + 0.01
                        || s.x + s.w <= r.x + 0.01
                        || r.y + r.h <= s.y + 0.01
                        || s.y + s.h <= r.y + 0.01;
                    assert!(apart && a.id != b.id, "{a:?} over {b:?}");
                }
            }
        }
    }
}

#[test]
fn keys_reach_everything() {
    let shared = desk(true);
    let all: Vec<Flag> = (1..=30)
        .map(|i| {
            let mut f = suspicious(&shared);
            f.id = i;
            f
        })
        .collect();
    let mut p = page(&shared, all, Vec::new());
    let key = |p: &mut Notifications, vk: VIRTUAL_KEY| {
        let used = p.on_event(&Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        });
        assert!(used, "{vk:?}");
        let focus = draw(p, SMALLEST).focus;
        p.on_event(&Event::Focus(focus));
        let ui = draw(p, SMALLEST);
        let w = ui.focused().expect("the focus is lost").clone();
        assert!(w.rect.h > 20.0, "not in view: {w:?}");
        w.id
    };
    assert_eq!(key(&mut p, VK_DOWN), row_id(p.all[0].key()));
    assert_eq!(key(&mut p, VK_DOWN), row_id(p.all[1].key()));
    assert_eq!(key(&mut p, VK_END), row_id(p.all[29].key()));
    assert_eq!(key(&mut p, VK_HOME), row_id(p.all[0].key()));
    // Tab goes to each button of the open entry, and that comes into view.
    let mut ui = draw(&mut p, SMALLEST);
    let mut met = Vec::new();
    for _ in 0..14 {
        ui.focus_next();
        p.on_event(&Event::Focus(ui.focus));
        let now = draw(&mut p, SMALLEST);
        let w = now.focused().expect("the focus is lost");
        assert!(w.rect.h > 20.0, "not in view: {w:?}");
        met.push(w.name.clone());
        ui.widgets = now.widgets;
    }
    for name in [
        "End:",
        "Disable:",
        "Block network:",
        "Keep:",
        "Later:",
        "Copy path",
        "Details",
    ] {
        assert!(met.iter().any(|m| m.starts_with(name)), "{name}: {met:?}");
    }
}

/// A page that stands still, for the pictures.
fn shot(name: &str, p: &mut Notifications, size: (f32, f32), zoom: u32) {
    for (theme, t) in gallery::themes() {
        let name = format!("ai-{name}-{theme}");
        frame(&name, Page::Notifications, p, None, size, zoom, &t);
    }
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn flags_visual() {
    let shared = desk(true);
    lock(&shared.activity).insert(NOTES, [i64::MAX, unix_now() - 90_000, 0, 0]);
    lock(&shared.apps).saw(NOTES, unix_now() - 40_000);
    let ready = |mut p: Notifications, file| {
        looked(&mut p, file);
        p
    };
    let known = || vec![client(1, ClientState::Allowed)];

    shot(
        "none",
        &mut page(&shared, Vec::new(), Vec::new()),
        DEFAULT,
        100,
    );
    shot(
        "quiet",
        &mut page(&shared, Vec::new(), known()),
        SMALLEST,
        100,
    );
    let mut asks = page(
        &shared,
        vec![suspicious(&shared)],
        vec![client(1, ClientState::Asked)],
    );
    shot("client", &mut asks, DEFAULT, 100);
    let mut script = client(1, ClientState::Asked);
    script.path = Some(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into());
    script.signer = Some("Microsoft Windows".into());
    let mut script = page(&shared, Vec::new(), vec![script]);
    shot("client-script", &mut script, DEFAULT, 100);
    let mut one = ready(
        page(&shared, vec![suspicious(&shared)], known()),
        File::Same,
    );
    shot("one", &mut one, DEFAULT, 100);
    shot("one-150", &mut one, DEFAULT, 150);
    shot("one-small", &mut one, SMALLEST, 150);
    let mut changed = ready(
        page(&shared, vec![suspicious(&shared)], known()),
        File::Changed,
    );
    shot("changed", &mut changed, DEFAULT, 100);
    let mut gone = ready(
        page(&shared, vec![suspicious(&shared)], known()),
        File::Gone,
    );
    shot("gone", &mut gone, DEFAULT, 100);

    let guard = State {
        guard: Some(Guard::Security),
        ..State::default()
    };
    lock(&shared.rules).apps.insert(AGENT, guard);
    let mut agent = flag(
        &shared,
        2,
        AGENT,
        Level::Dangerous,
        "It reads every file on the PC and talks to a server all the time. That is what spyware does.",
    );
    agent.suggest = Suggest::End;
    let many = || {
        let ext = format!("{}:x", Kind::ExtAdded as u8);
        let mut all = vec![
            suspicious(&shared),
            agent.clone(),
            other(
                &shared,
                3,
                About::Startup("a".into()),
                "a",
                "Harbor Updater",
                r"C:\Program Files\Harbor\update.exe",
            ),
            other(
                &shared,
                4,
                About::Event(3),
                &ext,
                "Dark pages for every site",
                "",
            ),
            flag(
                &shared,
                5,
                EXPLORER,
                Level::Look,
                "It uses more memory than usual.",
            ),
            flag(&shared, 6, BROWSER, Level::Look, "It has 27 processes."),
            other(
                &shared,
                7,
                About::Driver("a".into()),
                "a",
                "WinRing0",
                r"C:\Windows\System32\drivers\x.sys",
            ),
        ];
        all[4].state = FlagState::Later;
        (all[5].state, all[5].decided) = (FlagState::Kept, Some(unix_now() - 500));
        (all[6].state, all[6].decided) = (FlagState::Acted, Some(unix_now() - 90_000));
        let mut done = suspicious(&shared);
        (done.id, done.state, done.verb) = (8, FlagState::Acted, Some(Suggest::Block));
        done.decided = Some(unix_now() - 200_000);
        all.push(done);
        all
    };
    let mut p = page(&shared, many(), known());
    shot("many", &mut p, DEFAULT, 100);
    shot("many-small", &mut p, SMALLEST, 100);
    p.show(None);
    shot("closed", &mut p, DEFAULT, 150);
    p.show(Some(Key::Flag(4)));
    shot("extension", &mut p, DEFAULT, 100);
    p.show(Some(Key::Flag(7)));
    shot("driver", &mut p, DEFAULT, 100);
    p.show(Some(Key::Flag(6)));
    shot("kept", &mut p, DEFAULT, 100);
    // Another program holds the clipboard, and the pointer is on a button.
    p.message = "It was not copied: another program is using the clipboard. Try again.".into();
    let front = Front {
        hot: Some(button_id(6, Do::Again)),
        ..Front::default()
    };
    let t = crate::ui::events::tests::contrast();
    frame_with(
        "ai-contrast",
        Page::Notifications,
        &mut p,
        None,
        DEFAULT,
        100,
        &t,
        front,
    );
}

// --- What Task Control finds itself ---

fn keys(p: &Notifications) -> Vec<Key> {
    p.all.iter().map(Entry::key).collect()
}

fn state_of(p: &Notifications, id: i64) -> FlagState {
    p.entry(Key::Alert(id)).unwrap().state()
}

#[test]
fn alerts_and_flags_are_one_list_and_the_worst_opens() {
    let shared = desk(true);
    let mut p = told(&shared, vec![busy(&shared), crash(&shared), hangs(&shared)]);
    // What goes on is before what is past.
    assert_eq!(keys(&p), [2, 3, 1].map(Key::Alert));
    assert_eq!((p.open, p.badge()), (Some(Key::Alert(2)), 3));
    let worst = flag(&shared, 1, NOTES, Level::Dangerous, "a");
    shared.flags_gen.fetch_add(1, Relaxed);
    p.on_event(&Event::Tick);
    answer(&mut p, vec![worst.clone()], Vec::new());
    // It does not push away what is being read.
    assert_eq!(p.open, Some(Key::Alert(2)));
    assert_eq!(keys(&p)[3], Key::Flag(1));
    p.fresh = true;
    p.load_again();
    answer(&mut p, vec![worst], Vec::new());
    assert_eq!(keys(&p)[..2], [Key::Alert(2), Key::Flag(1)]);
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "Your AI flagged Field Notes, Dangerous");
    find(&ui, "Chatter is not answering, Serious, Now, for 2 min");
    find(&ui, "4 things wait for your decision");
}

#[test]
fn a_decision_settles_in_its_place_and_can_be_undone() {
    let shared = desk(true);
    let mut p = told(&shared, vec![busy(&shared), crash(&shared)]);
    press(&mut p, "It is normal:");
    assert_eq!(decided(), [Choice::Alert(3, FlagState::Kept, None)]);
    assert_eq!((keys(&p)[0], p.badge()), (Key::Alert(3), 1));
    assert_eq!(p.grab, Some(row_id(Key::Alert(1))));
    let words = "Cloud Drive keeps the processor busy: You will not be told again";
    find(&draw(&mut p, DEFAULT), words);
    // The answer of the database moves nothing.
    let mut kept = busy(&shared);
    (kept.state, kept.decided) = (FlagState::Kept, Some(unix_now()));
    ENGINE.set(vec![kept.clone(), crash(&shared)]);
    answer(&mut p, Vec::new(), Vec::new());
    find(&draw(&mut p, DEFAULT), words);
    press(&mut p, "Undo:");
    assert_eq!(decided(), [Choice::Alert(3, FlagState::Waiting, None)]);
    assert_eq!((p.open, p.badge()), (Some(Key::Alert(3)), 2));

    // Once the user goes on, it stands among those decided.
    press(&mut p, "It is normal:");
    decided();
    answer(&mut p, Vec::new(), Vec::new());
    p.show(Some(Key::Alert(1)));
    assert_eq!(keys(&p), [1, 3].map(Key::Alert));
    let ui = draw(&mut p, DEFAULT);
    assert!(!names(&ui).iter().any(|n| n.starts_with("Undo")));
    find(&ui, "Decided, 1");
}

#[test]
fn what_was_done_is_said_and_undone_only_where_it_can_be() {
    let shared = desk(true);
    for (act, words, undo) in [
        (Act::End, "Ended", None),
        (
            Act::LowerPriority,
            "Lower priority",
            Some(Verb::Priority(None)),
        ),
    ] {
        let mut p = told(&shared, vec![busy(&shared)]);
        press(&mut p, &format!("{}:", alert::label(act, Cause::Cpu)));
        let verb = alert::verb(act).unwrap();
        let run = |verb| Cmd::ActFor {
            key: Key::Alert(3),
            app: DRIVE,
            verb,
            changed: false,
        };
        assert_eq!((p.commands(), decided()), (vec![run(verb)], vec![]));
        // `Flow` has done it.
        let rules = State {
            prio: Some(Prio::BelowNormal),
            ..State::default()
        };
        lock(&shared.rules).apps.insert(DRIVE, rules);
        let mut done = busy(&shared);
        (done.state, done.done, done.decided) = (FlagState::Acted, Some(act), Some(unix_now()));
        news(&mut p, vec![done]);
        assert_eq!((p.open, p.badge()), (None, 0));
        let ui = draw(&mut p, DEFAULT);
        find(&ui, "All is well.");
        find(
            &ui,
            &format!("Cloud Drive keeps the processor busy: {words}"),
        );
        match undo {
            Some(verb) => {
                press(&mut p, "Undo:");
                assert_eq!(p.commands(), [run(verb)]);
            }
            None => assert!(!names(&ui).iter().any(|n| n.starts_with("Undo"))),
        }
    }
}

#[test]
fn every_cause_can_be_read_and_every_button_does_something() {
    let shared = desk(true);
    lock(&shared.live).procs.retain(|_, app| *app != EDITOR);
    for cause in Cause::ALL {
        for live in [false, true] {
            let mut a = alert(
                &shared,
                1,
                if cause == Cause::Crash { EDITOR } else { DRIVE },
                cause,
                60,
            );
            a.live = live;
            let mut p = told(&shared, vec![a.clone()]);
            let ui = draw(&mut p, DEFAULT);
            let of = |w: &&Widget| (ALERT_BUTTONS..ALERT_ROWS).contains(&w.action);
            let all: Vec<Widget> = ui.widgets.iter().filter(of).cloned().collect();
            assert!(!all.is_empty(), "{cause:?}");
            for w in all.iter().filter(|w| w.enabled) {
                let mut p = told(&shared, vec![a.clone()]);
                assert!(p.on_event(&Event::Action(w.action)));
                assert_ne!(p.commands().len() + decided().len(), 0, "{w:?}");
            }
            let main = p.alert_card(&a);
            let main = main.iter().filter_map(|part| match part {
                Part::Buttons(all, _) => Some(all.iter().flatten().filter(|b| b.main).count()),
                _ => None,
            });
            assert!(main.sum::<usize>() < 2, "{cause:?}: one is recommended");
        }
    }
    // A late click reaches no other alert.
    let mut p = told(&shared, vec![busy(&shared), crash(&shared)]);
    let other = alert::button_id(1, On::Act(Act::Open));
    assert!(!p.on_event(&Event::Action(other)));
}

/// The game is the video editor.
fn stutters(shared: &Shared, beside: Option<(&str, Option<u32>)>) -> Alert {
    let mut a = alert(shared, 7, EDITOR, Cause::Stutter, 25 * 60);
    (a.level, a.value, a.first) = (Level::Look, Some(14), a.last - 590);
    let fact = |n: &str, t: String| (n.into(), t);
    a.facts = vec![
        fact("Stutters", "14 in 52 minutes".into()),
        fact("Longest", "210 ms".into()),
        fact("Worst time", "21:14 to 21:24".into()),
    ];
    if let Some((what, app)) = beside {
        a.usual = app.map(u64::from);
        a.facts.extend(match what == LASTING {
            true => vec![fact("Nearly all the time", FULL.into())],
            false => vec![
                fact("At the same time", format!("{what}, 9 of 14")),
                fact("While it ran well", "Only 4% of the time".into()),
            ],
        });
    }
    a
}

const FULL: &str = "The graphics memory was full";
/// The graphics memory was full nearly the whole time.
const LASTING: &str = "";
const DRIVE_BUSY: (&str, Option<u32>) = ("Cloud Drive used the disk", Some(DRIVE));
/// The app with the longest name.
const ASSIST: u32 = 12;

#[test]
fn a_game_that_stuttered_leads_to_the_app_or_to_the_drivers() {
    let shared = desk(true);
    let labels = |p: &Notifications, a: &Alert| -> Vec<String> {
        let card = p.alert_card(a);
        let full = card.iter().find_map(|part| match part {
            Part::Buttons(all, super::part::Line::Full) => Some(all),
            _ => None,
        });
        let all = full.unwrap().iter().flatten();
        all.map(|b| format!("{}{}", b.label, if b.main { "!" } else { "" }))
            .collect()
    };
    let drivers = Cmd::Find(About::Driver(String::new()), String::new());
    let long = "Quick Assist used the processor";
    for (beside, first, goes) in [
        (
            Some(DRIVE_BUSY),
            "Show Cloud Drive",
            Cmd::Open(Panel::App(DRIVE)),
        ),
        (
            Some((long, Some(ASSIST))),
            "Show Quick Assist and Remote\u{2026}",
            Cmd::Open(Panel::App(ASSIST)),
        ),
        (None, "Find the driver", drivers),
        (Some((FULL, None)), "Details", Cmd::Open(Panel::App(EDITOR))),
        (
            Some((LASTING, None)),
            "Details",
            Cmd::Open(Panel::App(EDITOR)),
        ),
    ] {
        let a = stutters(&shared, beside);
        let mut p = told(&shared, vec![a.clone()]);
        let want = [&format!("{first}!"), "OK", "Don't tell me again"];
        assert_eq!(labels(&p, &a), want);
        let name = match beside {
            Some((_, Some(ASSIST))) => "Show Quick Assist and Remote Support Session Host for \
                                        Enterprise Desktops: Video Editor"
                .into(),
            _ => format!("{first}: Video Editor"),
        };
        press(&mut p, &name);
        assert_eq!((p.commands(), decided()), (vec![goes], vec![]));
        // It waits until the user says so.
        assert_eq!(state_of(&p, 7), FlagState::Waiting);
    }
    let mut p = told(&shared, vec![stutters(&shared, Some(DRIVE_BUSY))]);
    press(&mut p, "That time on the graph");
    let gpu = |c: &Cmd| {
        matches!(
            c,
            Cmd::Moment {
                measure: Measure::Gpu,
                ..
            }
        )
    };
    assert!(p.commands().iter().any(gpu));
    press(&mut p, "OK:");
    assert_eq!(decided(), [Choice::Alert(7, FlagState::Acted, None)]);
    let mut p = told(&shared, vec![stutters(&shared, None)]);
    press(&mut p, "Don't tell me again:");
    assert_eq!(decided(), [Choice::Alert(7, FlagState::Kept, None)]);
    let said = "Video Editor stuttered: You will not be told again";
    find(&draw(&mut p, DEFAULT), said);
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn alert_of_stutters_visual() {
    let shared = desk(true);
    let long = "Quick Assist and Remote Support Session Host for Enterprise Desktops used the \
                processor";
    for (name, beside) in [
        ("app", Some(DRIVE_BUSY)),
        ("long", Some((long, Some(ASSIST)))),
        ("memory", Some((FULL, None))),
        ("lasting", Some((LASTING, None))),
        ("nothing", None),
    ] {
        let mut a = stutters(&shared, beside);
        a.count = 1 + u32::from(name == "memory");
        let mut p = told(&shared, [vec![a], older(&shared)].concat());
        for (look, size, zoom) in [
            ("", DEFAULT, 100),
            ("-small", SMALLEST, 100),
            ("-150", DEFAULT, 150),
        ] {
            for (theme, t) in gallery::themes() {
                let name = format!("alerts-stutter-{name}{look}-{theme}");
                frame(&name, Page::Notifications, &mut p, None, size, zoom, &t);
            }
        }
    }
}

#[test]
fn what_is_over_or_runs_again_is_not_asked_about_in_vain() {
    let shared = desk(true);
    let mut p = told(&shared, vec![hangs(&shared)]);
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "Wait:");
    let mut over = hangs(&shared);
    (over.live, over.level) = (false, Level::Look);
    news(&mut p, vec![over]);
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "Over since today");
    assert!(!names(&ui).iter().any(|n| n.contains("Now")));
    press(&mut p, "OK:");
    assert_eq!(decided(), [Choice::Alert(2, FlagState::Acted, None)]);
    assert_eq!(state_of(&p, 2), FlagState::Acted);

    // The user has started it again already.
    let mut p = told(&shared, vec![crash(&shared)]);
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "It is running again.");
    assert!(!names(&ui).iter().any(|n| n.starts_with("Open again")));
    lock(&shared.live).procs.retain(|_, app| *app != EDITOR);
    find(&draw(&mut p, DEFAULT), "Open again:");
}

#[test]
fn a_page_that_is_not_seen_reads_nothing_and_still_counts() {
    let shared = desk(true);
    let mut p = told(&shared, vec![busy(&shared)]);
    draw(&mut p, DEFAULT);
    p.on_event(&Event::Tick);
    p.on_event(&Event::Tick);
    p.asked.clear();
    shared.alerts_waiting.store(4, Relaxed);
    shared.alerts_gen.fetch_add(1, Relaxed);
    p.on_event(&Event::Tick);
    assert_eq!((p.asked.len(), p.badge()), (0, 4));
    // A client that asks is known to nobody but the page.
    shared.flags_gen.fetch_add(1, Relaxed);
    p.on_event(&Event::Tick);
    assert_eq!(p.asked.len(), 1);
}

#[test]
fn an_entry_is_opened_from_elsewhere_even_before_it_is_known() {
    let shared = desk(true);
    let mut p = told(&shared, vec![hangs(&shared), crash(&shared)]);
    p.show_alert(Key::Alert(1));
    assert_eq!(p.open, Some(Key::Alert(1)));
    p.show_alert(Key::Alert(3));
    draw(&mut p, DEFAULT);
    ENGINE.set(vec![hangs(&shared), crash(&shared), busy(&shared)]);
    answer(&mut p, Vec::new(), Vec::new());
    assert_eq!(p.open, Some(Key::Alert(3)));
}

#[test]
fn each_alert_is_told_once_and_the_worst_of_several() {
    let shared = desk(true);
    let dir = crate::recorder::test_dir("alerts-told");
    let mut db = crate::db::open(&dir).unwrap().0.unwrap();
    let mut said = |all: Vec<Alert>| {
        ENGINE.set(all);
        tell_new(&shared, &mut db).unwrap();
        let new = take(&mut *lock(&shared.notices));
        let said = new.into_iter().map(|n| match n {
            Notice::Alert(a) => (a.id, a.more, a.act),
            other => panic!("{other:?}"),
        });
        said.collect::<Vec<_>>()
    };
    let all = vec![crash(&shared), hangs(&shared)];
    assert_eq!(said(all.clone()), [(2, 1, Some(Act::Later))]);
    assert_eq!(said(all), []);
    // What is over or decided is no news.
    let mut over = busy(&shared);
    over.live = false;
    let mut done = disk(&shared);
    done.state = FlagState::Kept;
    assert_eq!(said(vec![over, done]), []);
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_long_name_leaves_room_for_what_happened() {
    use crate::lang::{within, Lang};
    let shared = desk(true);
    let mut a = crash(&shared);
    assert_eq!(short_title(&a), a.title());
    a.name = "Remote Support Session Host for Enterprise Desktops and Laptops".into();
    for lang in [Lang::English, Lang::German, Lang::Spanish, Lang::Long] {
        within(lang, || {
            for cause in [Cause::Crash, Cause::NotResponding, Cause::Cpu, Cause::Disk] {
                (a.cause, a.count, a.live) = (cause, 12, false);
                a.first = a.last - 6 * 86_400;
                let title = short_title(&a);
                assert!(title.encode_utf16().count() <= 63, "{title}");
                assert!(title.starts_with("Rem"), "{title}");
            }
            // No name to shorten here.
            (a.cause, a.count) = (Cause::Restarted, 12);
            for days in [0, 1, 30] {
                a.first = a.last - days * 86_400;
                let title = short_title(&a);
                assert!(title.encode_utf16().count() <= 63, "{title}");
            }
        });
    }
    (a.cause, a.count) = (Cause::Crash, 3);
    let title = short_title(&a);
    assert!(title.contains("\u{2026} crashed 3 times"), "{title}");
}

#[test]
fn only_words_for_a_day_get_small_letters_in_a_sentence() {
    for (when, inside) in [
        ("Today, 14:30", "today, 14:30"),
        ("Gestern, 14:30", "gestern, 14:30"),
        ("Dec 26, 14:30", "Dec 26, 14:30"),
        ("26. Dez, 14:30", "26. Dez, 14:30"),
        ("2025-12-26, 14:30", "2025-12-26, 14:30"),
    ] {
        assert_eq!(alert::lower(when), inside);
    }
}

#[test]
fn the_calm_page_says_only_what_is_known() {
    let now = 1_800_000_000;
    let week = |since, crashes, hangs| {
        let q = Quiet {
            since,
            crashes,
            hangs,
            ..Quiet::default()
        };
        foot::week(&q, now)
    };
    let long = Some(now - 30 * 86_400);
    assert_eq!(week(long, 2, 1), "Last 7 days: 2 crashes, 1 app that hung");
    assert_eq!(week(long, 0, 0), "Last 7 days: no crash, nothing hung");
    assert_eq!(week(Some(now - 86_400), 1, 0), "So far: 1 crash");
    assert_eq!(week(None, 0, 0), "So far: no crash, nothing hung");

    let with = |state, last| {
        let mut c = client(1, state);
        c.last = last;
        c
    };
    let says = |c: Client, on, trouble| foot::ai_line(&[c], on, trouble, now);
    let looked = with(ClientState::Allowed, Some(now - 7200));
    assert_eq!(
        says(looked.clone(), true, false),
        "Claude Desktop looked 2 hours ago"
    );
    assert_eq!(
        says(looked.clone(), false, false),
        "Your AI is switched off"
    );
    assert_eq!(
        says(looked, true, true),
        "Your AI cannot look at this PC now"
    );
    let new = with(ClientState::New, None);
    assert_eq!(
        says(new, true, false),
        "Claude Desktop is set up, and has not looked yet"
    );

    // One card until there is an AI, then one line. Both lead to "Your AI".
    let shared = desk(true);
    let mut p = told(&shared, Vec::new());
    let ui = draw(&mut p, DEFAULT);
    find(&ui, "All is well.");
    find(&ui, "Let your own AI look too.");
    press(&mut p, "Set up your AI");
    looks_after(&mut p, 7200);
    let ui = draw(&mut p, DEFAULT);
    assert!(!names(&ui).iter().any(|n| n.starts_with("Let your own AI")));
    press(&mut p, "Your AI: Claude Desktop looked");
    assert_eq!(p.commands(), [Cmd::Open(Panel::Ai), Cmd::Open(Panel::Ai)]);
}

#[test]
fn the_keyboard_reaches_the_foot_of_a_long_page() {
    let shared = desk(true);
    let all = (1..40).map(|i| alert(&shared, i, DRIVE, Cause::Unsafe, i * 60));
    let mut p = told(&shared, all.collect());
    let ui = draw(&mut p, SMALLEST);
    let last = find(&ui, "Set up your AI");
    assert!(last.rect.h == 0.0 && last.focusable(), "{last:?}");
    p.on_event(&Event::Focus(Some(YOUR_AI)));
    let ui = draw(&mut p, SMALLEST);
    assert!(find(&ui, "Set up your AI").rect.h > 20.0);
}

/// The history answers with three hours of values.
fn values(p: &mut Notifications, of: impl Fn(i64) -> f64) {
    let picture = |a: &&(u64, u64, Ask)| a.2 == Ask::Picture;
    let (id, turn, _) = *p
        .asked
        .iter()
        .find(picture)
        .expect("no picture was asked for");
    let Some(Key::Alert(alert)) = p.open else {
        panic!("no alert is open");
    };
    let from = unix_now() - 96 * 120;
    let pts = (0..96).map(|i| Pt {
        t: from + i * 120,
        avg: of(i),
        peak: of(i),
        n: 120,
    });
    p.to.send(Got::Picture(turn, alert, pts.collect())).unwrap();
    assert!(p.on_reply(id, Reply::Done));
}

const MAIL: u32 = 5;
const EDITOR: u32 = 2;
const DRIVE: u32 = 10;

fn crash(shared: &Shared) -> Alert {
    let mut a = alert(shared, 1, EDITOR, Cause::Crash, 480);
    (a.count, a.first, a.event) = (3, a.last - 4 * HOUR, Some(7));
    a.facts = vec![("Fault in".into(), "render.dll".into())];
    a
}

fn hangs(shared: &Shared) -> Alert {
    let mut a = alert(shared, 2, MAIL, Cause::NotResponding, 0);
    (a.live, a.level, a.first) = (true, Level::Dangerous, unix_now() - 140);
    a
}

fn busy(shared: &Shared) -> Alert {
    let mut a = alert(shared, 3, DRIVE, Cause::Cpu, 0);
    (a.live, a.first) = (true, unix_now() - 26 * 60);
    (a.value, a.usual) = (Some(3810), Some(420));
    a.facts = vec![("Runs since".into(), "Yesterday, 21:04".into())];
    a
}

fn disk(shared: &Shared) -> Alert {
    let mut a = alert(shared, 4, 0, Cause::DiskHealth, 3 * HOUR);
    (a.app, a.path, a.level) = (None, None, Level::Dangerous);
    a.name = "Disk 1, Samsung SSD 970".into();
    a.facts = vec![
        ("Spare space left".into(), "4%".into()),
        ("In use for".into(), "6 years".into()),
    ];
    a
}

fn older(shared: &Shared) -> Vec<Alert> {
    let mut all = vec![
        alert(shared, 20, NOTES, Cause::Unsafe, 26 * HOUR),
        alert(shared, 21, BROWSER, Cause::Memory, 50 * HOUR),
        alert(shared, 22, EDITOR, Cause::Crash, 80 * HOUR),
        alert(shared, 23, 0, Cause::Restarted, 130 * HOUR),
    ];
    let done = [
        (FlagState::Acted, Some(Act::Disable)),
        (FlagState::Acted, Some(Act::Restart)),
        (FlagState::Acted, Some(Act::Open)),
        (FlagState::Acted, None),
    ];
    for (a, (state, done)) in all.iter_mut().zip(done) {
        (a.state, a.done, a.decided) = (state, done, Some(a.last + 600));
    }
    (all[3].app, all[3].path) = (None, None);
    all
}

fn usual(i: i64) -> f64 {
    let wave = (i * 7919 % 41) as f64;
    match i {
        ..80 => 180.0 + wave * 5.0,
        i => (3500.0_f64).min((i - 79) as f64 * 900.0) + wave * 12.0,
    }
}

fn looks_after(p: &mut Notifications, secs: i64) {
    let mut c = client(1, ClientState::Allowed);
    c.last = Some(unix_now() - secs);
    p.ais = vec![c];
    lock(&p.shared.settings).insert("ai_on".into(), "1".into());
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn alerts_visual() {
    let shared = desk(true);
    let shot = |name: &str, p: &mut Notifications, size, zoom| {
        for (theme, t) in gallery::themes() {
            let name = format!("alerts-{name}-{theme}");
            frame(&name, Page::Notifications, p, None, size, zoom, &t);
        }
    };
    let mut p = told(&shared, Vec::new());
    shot("empty", &mut p, DEFAULT, 100);
    shot("empty-small", &mut p, SMALLEST, 150);
    p.quiet = Quiet::default();
    shot("new", &mut p, DEFAULT, 100);

    // The editor does not run any more.
    lock(&shared.live).procs.retain(|_, app| *app != EDITOR);
    let mut p = told(&shared, [vec![crash(&shared)], older(&shared)].concat());
    shot("crash", &mut p, DEFAULT, 100);
    shot("crash-small", &mut p, SMALLEST, 100);
    shot("crash-150", &mut p, DEFAULT, 150);

    let mut p = told(&shared, vec![busy(&shared)]);
    values(&mut p, usual);
    looks_after(&mut p, 2 * HOUR);
    shot("odd", &mut p, DEFAULT, 100);
    shot("odd-small", &mut p, SMALLEST, 150);

    let several = || {
        let mut aside = alert(&shared, 9, 0, Cause::DiskFull, 30 * HOUR);
        (aside.app, aside.path, aside.state) = (None, None, FlagState::Later);
        aside.name = "D: Data".into();
        let mut over = alert(&shared, 8, BROWSER, Cause::NotResponding, 2 * HOUR);
        over.level = Level::Look;
        let mut all = vec![hangs(&shared), disk(&shared), crash(&shared), busy(&shared)];
        all.extend([over, aside]);
        all.extend(older(&shared));
        all
    };
    let mut p = told(&shared, several());
    p.all.push(Entry::Flag(suspicious(&shared)));
    p.arrange(&[]);
    looks_after(&mut p, 9 * 60);
    shot("several", &mut p, DEFAULT, 100);
    shot("several-small", &mut p, SMALLEST, 100);
    shot("several-150", &mut p, DEFAULT, 150);
    p.show(Some(Key::Alert(4)));
    shot("disk", &mut p, DEFAULT, 100);
    p.show(Some(Key::Alert(8)));
    shot("over", &mut p, DEFAULT, 100);
    p.show(None);
    shot("closed", &mut p, DEFAULT, 100);

    // The last one was just decided.
    let mut p = told(&shared, [vec![busy(&shared)], older(&shared)].concat());
    press(&mut p, &format!("{}:", t!("It is normal")));
    looks_after(&mut p, 2 * HOUR);
    decided();
    shot("decided", &mut p, DEFAULT, 100);
    p.show(Some(Key::Alert(20)));
    shot("decided-open", &mut p, DEFAULT, 100);

    let mut hot = alert(&shared, 5, EDITOR, Cause::Hot, 0);
    (hot.live, hot.level, hot.first) = (true, Level::Dangerous, unix_now() - 400);
    (hot.value, hot.usual) = (Some(970), Some(900));
    let mut p = told(&shared, vec![hot]);
    values(&mut p, |i| 480.0 + i as f64 * 5.1 + (i * 7919 % 23) as f64);
    shot("hot", &mut p, DEFAULT, 100);
    let mut p = told(&shared, several());
    let t = crate::ui::events::tests::contrast();
    let front = Front {
        hot: Some(alert::button_id(2, On::Act(Act::End))),
        ..Front::default()
    };
    let page = Page::Notifications;
    frame_with(
        "alerts-contrast",
        page,
        &mut p,
        None,
        DEFAULT,
        100,
        &t,
        front,
    );
}
