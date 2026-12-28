use windows::core::HSTRING;
use windows::Data::Json::JsonObject;

use super::*;
use crate::ai::Access;
use crate::ui::gallery::{self, desk, frame, DEFAULT, SMALLEST};
use crate::ui::notifications::tests::DECIDED;
use crate::ui::notifications::{self};

fn panel(on: bool) -> AiPanel {
    let shared = desk(true);
    let value = if on { "1" } else { "0" };
    lock(&shared.settings).insert(ON.into(), value.into());
    let mut p = AiPanel::new(&shared);
    p.load();
    p
}

/// The database answers.
fn answer(p: &mut AiPanel, clients: Vec<Client>, log: Vec<Entry>) {
    let id = p.asked.expect("nothing was asked");
    p.to.send(Got::Stored(clients, log)).unwrap();
    assert!(p.on_reply(id, Reply::Done));
}

fn client(id: i64, name: &str, state: ClientState) -> Client {
    let came = state != ClientState::New;
    Client {
        id,
        name: name.into(),
        state,
        path: came.then(|| r"C:\Users\Somebody\AppData\Local\AnthropicClaude\claude.exe".into()),
        signer: came.then(|| "Anthropic, PBC".into()),
        sha256: None,
        made: 1_800_000_000,
        last: came.then_some(crate::ui::events::unix_now() - 300),
    }
}

fn asked(i: i64) -> Entry {
    Entry {
        t: crate::ui::events::unix_now() - 300 - i * 9,
        client: 1,
        ask: (i % 9) as u8,
        about: if i % 9 == 2 { "app-1" } else { "" }.into(),
        bytes: 900 + i as u32 * 4100,
        status: if i == 3 { Status::Wait } else { Status::Ok },
    }
}

fn draw(p: &mut AiPanel) -> Ui {
    let mut g = Gfx::offscreen(500, 900, 96.0).unwrap();
    let mut ui = Ui::default();
    let t = gallery::themes()[0].1.clone();
    ui.begin();
    g.begin(t.panel);
    p.draw(&mut g, &mut ui, rect(16.0, 60.0, 468.0, 840.0), &t);
    assert!(!g.end());
    for (i, a) in ui.widgets.iter().enumerate() {
        assert!(!a.name.is_empty() && a.rect.x + a.rect.w <= 493.0, "{a:?}");
        for b in &ui.widgets[i + 1..] {
            assert!(a.id != b.id, "{a:?} and {b:?}");
        }
    }
    ui
}

fn press(p: &mut AiPanel, name: &str) {
    let ui = draw(p);
    let hit = ui
        .widgets
        .iter()
        .find(|w| w.name.starts_with(name) && w.action != 0);
    let action = hit.unwrap_or_else(|| panic!("no {name}")).action;
    assert!(p.on_event(&Event::Action(action)));
}

fn says(p: &mut AiPanel, text: &str) -> bool {
    draw(p).widgets.iter().any(|w| w.name.contains(text))
}

#[test]
fn what_is_given_is_said_before_the_switch() {
    let mut p = panel(false);
    let ui = draw(&mut p);
    let at = |name: &str| ui.widgets.iter().position(|w| w.name.contains(name));
    let switch = at("Let my AI look").unwrap();
    for text in [
        "open connections",
        "hosts file changes",
        "goes to the company that runs the AI",
        "Task Control cannot stop that",
    ] {
        assert!(at(text).unwrap() < switch, "{text}");
    }
    // Nothing can be added while it is off.
    assert!(at("Add").is_none() && at("command lines").is_none());

    let (tx, rx) = channel();
    p.shared.writer.set(tx).ok().unwrap();
    press(&mut p, "Let my AI look");
    let stored = |on: &str| match rx.try_recv() {
        Ok(WriterMsg::Setting(key, value)) => (key, value) == (on.into(), "1".into()),
        _ => false,
    };
    assert!(stored("ai_on") && is_on(&p.shared));
    press(&mut p, "Show it command lines");
    assert!(stored(view::COMMANDS));
}

#[test]
fn what_keeps_an_ai_out_is_said() {
    let trouble = [
        (Access::Taken, "another program uses the name"),
        (Access::OtherUser, "another account"),
        (Access::Failed, "Windows refused it"),
    ];
    for (access, text) in trouble {
        let mut p = panel(true);
        assert!(!says(&mut p, text));
        *lock(&p.shared.ai_access) = access;
        assert!(says(&mut p, text));
        // Switched off, there is nothing that does not work.
        lock(&p.shared.settings).insert(ON.into(), "0".into());
        assert!(!says(&mut p, text));
    }
}

#[test]
fn the_text_for_an_ai_is_right_for_every_path() {
    let key = [0x0F; 16];
    let exe = r"C:\Program Files\T\u00e4sk 'n' Control\taskcontrol.exe";
    for kind in [Kind::Desktop, Kind::Other] {
        let text = setup_text(kind, exe, &key);
        let part = |o: &JsonObject, name: &str| o.GetNamedObject(&HSTRING::from(name)).unwrap();
        let all = JsonObject::Parse(&HSTRING::from(text)).unwrap();
        let ours = part(&part(&all, "mcpServers"), "task-control");
        let command = ours.GetNamedString(&HSTRING::from("command")).unwrap();
        assert_eq!(command.to_string_lossy(), exe);
        let args = ours.GetNamedArray(&HSTRING::from("args")).unwrap();
        assert_eq!(args.GetStringAt(0).unwrap().to_string_lossy(), "--mcp");
        let env = part(&ours, "env");
        let key = env.GetNamedString(&HSTRING::from(KEY_VARIABLE)).unwrap();
        assert_eq!(key.to_string_lossy(), "0f".repeat(16));
    }
    let line = setup_text(Kind::Code, exe, &key);
    assert!(!line.contains('\n'));
    assert!(line.ends_with(&format!("task-control \"--\" \"{exe}\" --mcp")));
    // The name is not taken for another variable.
    assert!(!line.contains(&format!("{} task-control", "0f".repeat(16))));
}

/// They are written twice, as `ai` is not marked.
#[test]
fn the_trouble_is_what_ai_says() {
    for access in [
        Access::Off,
        Access::Starting,
        Access::On,
        Access::Taken,
        Access::OtherUser,
        Access::Failed,
    ] {
        assert_eq!(trouble(access), access.trouble());
    }
}

#[test]
fn only_our_own_name_of_a_client_is_translated() {
    let long = |name: &str| lang::within(lang::Lang::Long, || client_name(name));
    let other = long("Another AI");
    assert_ne!(other, "Another AI");
    assert_eq!(long("Another AI 2"), format!("{other} 2"));
    for name in ["Claude Code 2", "Another AI\u{e9}", "Another AI of mine"] {
        assert_eq!(long(name), name);
    }
    assert_eq!(client_name("Another AI 2"), "Another AI 2");
    // What is stored stays English.
    let taken = [client(1, "Another AI", ClientState::New)];
    let free = || free_name(KINDS[2].1, &taken);
    assert_eq!(lang::within(lang::Lang::Long, free), "Another AI 2");
}

#[test]
fn an_ai_is_added_once_and_its_text_is_not_kept() {
    let mut p = panel(true);
    answer(
        &mut p,
        vec![client(1, "Claude Code", ClientState::Allowed)],
        Vec::new(),
    );
    assert_eq!(free_name("Claude Code", &p.clients), "Claude Code 2");
    press(&mut p, "Add Claude Code");
    let id = p.adding.unwrap().0;
    // A second click meanwhile adds no second one.
    assert!(!p.on_event(&Event::Action(ADD)));
    p.to.send(Got::Key(Some([1; 16]))).unwrap();
    assert!(p.on_reply(id, Reply::Done));
    assert!(says(&mut p, "claude mcp add"));
    assert!(says(&mut p, "stays out of the clipboard history"));
    press(&mut p, "Copy");
    assert!(says(&mut p, "Copied"));
    let (text, secret) = actions::COPIED.take();
    assert!(text.contains("claude mcp add") && secret);
    press(&mut p, "Done");
    assert!(!says(&mut p, "claude mcp add"));

    press(&mut p, "Add Another AI");
    let id = p.adding.unwrap().0;
    p.on_reply(id, Reply::Failed);
    assert!(says(&mut p, "It could not be added"));
}

#[test]
fn removing_asks_first() {
    DECIDED.take();
    let mut p = panel(true);
    let all = vec![
        client(1, "Claude Desktop", ClientState::Asked),
        client(2, "Claude Code", ClientState::Allowed),
    ];
    answer(&mut p, all, Vec::new());
    press(&mut p, "Decide: Claude Desktop");
    assert_eq!(p.commands(), [Cmd::Go(Page::Notifications)]);
    press(&mut p, "Remove: Claude Code");
    let tag = match &p.commands()[..] {
        [Cmd::Ask(d)] => {
            assert_eq!((d.owner, d.title.as_str()), (OWNER, "Remove Claude Code?"));
            d.tag
        }
        other => panic!("{other:?}"),
    };
    let answer = |button| Event::Answer {
        tag,
        button,
        checked: false,
    };
    p.on_event(&answer(0));
    assert_eq!(DECIDED.take(), []);
    p.on_event(&answer(1));
    assert_eq!(DECIDED.take(), [notifications::Choice::Remove(2)]);
    assert_eq!(p.clients.len(), 1);
}

#[test]
fn clients_and_log_are_read() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE ai_client(id INTEGER PRIMARY KEY, name TEXT NOT NULL, key BLOB NOT NULL UNIQUE,
           state INTEGER NOT NULL, path TEXT, signer TEXT, sha256 BLOB, made INTEGER NOT NULL, last INTEGER);
         CREATE TABLE ai_log(id INTEGER PRIMARY KEY, t INTEGER NOT NULL, client INTEGER NOT NULL,
           ask INTEGER NOT NULL, about TEXT NOT NULL, bytes INTEGER NOT NULL, status INTEGER NOT NULL);
         INSERT INTO ai_client VALUES(1, 'a', x'01', 2, 'p', 's', zeroblob(32), 5, 6);
         INSERT INTO ai_client VALUES(2, 'b', x'02', 99, NULL, NULL, x'00', 5, NULL);
         INSERT INTO ai_log VALUES(1, 10, 1, 0, '', 7, 0), (2, 11, 1, 2, 'app-1', 8, 1);",
    )
    .unwrap();
    let all = clients::list(&db).unwrap();
    assert_eq!(all[0].state, ClientState::Allowed);
    assert_eq!((all[0].sha256, all[0].last), (Some([0; 32]), Some(6)));
    // What this version does not know is not allowed.
    assert_eq!((all[1].state, all[1].sha256), (ClientState::Refused, None));
    let log = clients::recent(&db, MOST).unwrap();
    assert_eq!((log[0].t, log[1].t), (11, 10));
    assert_eq!(status_name(log[0].status), "Waited for you");
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn ai_panel_visual() {
    let shot = |name: &str, p: AiPanel, size, zoom| {
        let shared = p.shared.clone();
        let mut page = notifications::open(&shared).unwrap();
        let mut p: Box<dyn Screen> = Box::new(p);
        for (theme, t) in gallery::themes() {
            let name = format!("aipanel-{name}-{theme}");
            frame(
                &name,
                Page::Notifications,
                &mut *page,
                Some(&mut p),
                size,
                zoom,
                &t,
            );
        }
    };
    shot("off", panel(false), DEFAULT, 100);
    shot("off-small", panel(false), SMALLEST, 150);
    let mut p = panel(true);
    let all = vec![
        client(1, "Claude Desktop", ClientState::Allowed),
        client(2, "Claude Code", ClientState::Asked),
        client(3, "Another AI", ClientState::New),
    ];
    answer(&mut p, all, (0..12).map(asked).collect());
    shot("on", p, DEFAULT, 100);
    let p = panel(true);
    *lock(&p.shared.ai_access) = Access::Taken;
    shot("taken", p, SMALLEST, 150);
    for (i, (kind, name)) in KINDS.iter().enumerate() {
        let mut p = panel(true);
        answer(&mut p, Vec::new(), Vec::new());
        p.added(*kind, Some([0xA7; 16]));
        let zoom = if i == 0 { 150 } else { 100 };
        shot(
            &format!("setup-{}", name.replace(' ', "-")),
            p,
            DEFAULT,
            zoom,
        );
    }
}
