use std::cell::RefCell;

use super::*;
use crate::ai::Subject;
use crate::control::State;
use crate::ui::gallery::{self, desk, frame, frame_with, Front, DEFAULT, SMALLEST};

thread_local! {
    /// What the user has decided, in place of `ai::decide`.
    pub static DECIDED: RefCell<Vec<Choice>> = const { RefCell::new(Vec::new()) };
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
    let stored = |a: &&(u64, u64, Ask)| matches!(a.2, Ask::Stored(_));
    let (id, turn, _) = *p.asked.iter().find(stored).expect("nothing was asked");
    p.to.send(Got::Stored(turn, Stored { flags, clients }))
        .unwrap();
    assert!(p.on_reply(id, Reply::Done));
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
    let seen = seen(p.open.unwrap(), file);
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
                flag: 1,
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
        assert_eq!(p.open, Some(2));
        press(&mut p, name);
        assert_eq!(decided(), [Choice::Flag(2, state, None)]);
        assert_eq!((p.open, p.badge()), (None, 1));
        // The keyboard goes on with what still waits.
        assert_eq!(p.grab, Some(row_id(1)));
    }
    // A click that comes late does not reach another flag.
    let mut p = page(&shared, all(), Vec::new());
    p.show(Some(1));
    assert!(!p.on_event(&Event::Action(button_id(2, Do::Keep))));
    assert_eq!(decided(), []);
}

#[test]
fn the_worst_comes_first_but_nothing_moves_while_somebody_looks() {
    let shared = desk(true);
    let order = |p: &Notifications| p.flags.iter().map(|f| f.id).collect::<Vec<_>>();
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
    assert_eq!((order(&p), p.open), (vec![4, 3, 5], Some(4)));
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
        press(&mut p, "Field Notes");
        press(&mut p, name);
        match back {
            Some(verb) => {
                let act = Cmd::ActFor {
                    flag: 1,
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
    assert_eq!(key(&mut p, VK_DOWN), row_id(p.flags[0].id));
    assert_eq!(key(&mut p, VK_DOWN), row_id(p.flags[1].id));
    assert_eq!(key(&mut p, VK_END), row_id(p.flags[29].id));
    assert_eq!(key(&mut p, VK_HOME), row_id(p.flags[0].id));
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
fn notifications_visual() {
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
    p.show(Some(4));
    shot("extension", &mut p, DEFAULT, 100);
    p.show(Some(7));
    shot("driver", &mut p, DEFAULT, 100);
    p.show(Some(6));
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
