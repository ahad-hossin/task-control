//! All on made-up apps: nothing here is installed, uninstalled, started or removed.

use std::cell::RefCell;
use std::path::PathBuf;

use super::*;
use crate::control::{Job, Report};
use crate::model::ProcKey;
use crate::ui::apps::unix_now;
use crate::ui::dialog::Dialog;
use crate::ui::gallery::{frame_with, themes, Front, DEFAULT, SMALLEST};
use crate::ui::screens::Page as Pages;
use crate::uninstall::{Find, Hive, How, Notes, Origin, Outcome};

thread_local! {
    /// What `Installed::send` was given.
    pub static ORDERS: RefCell<Vec<Order>> = const { RefCell::new(Vec::new()) };
}

const DAY: i64 = 86_400;
const MB: u64 = 1 << 20;

fn orders() -> Vec<Order> {
    ORDERS.with_borrow_mut(take)
}

/// Name, publisher, megabytes, days since the installation and the last use.
type Made = (&'static str, &'static str, u64, i64, i64);
#[rustfmt::skip]
const SOME: [Made; 26] = [
    ("Harbor Browser", "Harbor Labs LLC", 612, 410, 0),
    ("Pixel Studio", "Northwind Traders", 4260, 92, 71),
    ("Video Editor", "Northwind Traders", 9830, 200, 1),
    ("Chatter", "Contoso Audio", 388, 61, 0),
    ("Cloud Drive", "Fabrikam", 294, 640, 0),
    ("Dungeon of Echoes", "Tailspin Games", 48_200, 330, 214),
    ("Field Notes", "", 0, 12, 12),
    ("Quick Assist and Remote Support Session Host for Enterprise Desktops", "Wide World Importers", 77, 1200, -1),
    ("Sound Mixer", "Contoso Audio", 58, 61, 3),
    ("Keyboard Lights", "Litware", 210, 900, 0),
    ("Printer Monitor", "Litware", 34, 1400, -1),
    ("Photo Viewer", "Fabrikam", 122, 45, 40),
    ("Tax 2025", "Adatum", 845, 280, 262),
    ("Zip Tool", "Proseware", 6, 700, 19),
    ("Music Room", "Contoso Audio", 1830, 33, 6),
    ("Office Suite 2024", "Fabrikam", 3410, 500, 2),
    ("Code Desk", "Proseware", 540, 150, 0),
    ("Race Track 4", "Tailspin Games", 71_300, 24, 5),
    ("Font Pack", "Adatum", 0, -1, -1),
    ("Backup", "Northwind Traders", 95, 365, 1),
    ("Mail Room", "Fabrikam", 310, 420, 2),
    ("Map Maker", "Wide World Importers", 760, 88, 80),
    ("Password Safe", "Tailspin Security", 48, 610, 0),
    ("Runtime Library 14 (x64)", "Proseware", 22, 1100, -1),
    ("Screen Recorder", "Litware", 185, 70, 66),
    ("Weather", "Adatum", 41, 210, 17),
];

fn app(m: Made) -> App {
    let (name, publisher, mb, installed, used) = m;
    let ago = |days: i64| (days >= 0).then(|| unix_now() - days * DAY);
    App {
        id: uninstall::id(Origin::Machine, name),
        origin: Origin::Machine,
        name: name.into(),
        publisher: publisher.into(),
        version: "12.4.1".into(),
        size: (mb > 0).then_some(mb * MB),
        date: ago(installed),
        last_used: ago(used),
        icon: None,
        folder: Some(PathBuf::from(format!(r"C:\Program Files\{name}"))),
        how: How::Command(format!(r#""C:\Program Files\{name}\uninstall.exe""#)),
    }
}

fn some(n: usize) -> Vec<App> {
    let mut all: Vec<App> = SOME.into_iter().map(app).collect();
    if let Some(a) = all.iter_mut().find(|a| a.name == "Font Pack") {
        a.folder = None;
    }
    if let Some(a) = all.iter_mut().find(|a| a.name == "Zip Tool") {
        a.how = How::Missing;
    }
    if let Some(a) = all.iter_mut().find(|a| a.name == "Password Safe") {
        a.how = How::Refused("Its maker does not allow this");
    }
    for i in all.len()..n {
        let mut a = app(SOME[i % 26]);
        a.name = format!("{} {}", a.name, i / 26 + 1);
        a.id = uninstall::id(Origin::Machine, &a.name);
        all.push(a);
    }
    all.truncate(n);
    all
}

fn store() -> App {
    App {
        origin: Origin::Store,
        id: uninstall::id(Origin::Store, "Paint"),
        how: How::Package("Paint_1_x64__abc".into()),
        ..app(("Paint Box", "Adatum", 130, 20, 4))
    }
}

/// The page with its list read.
fn page(n: usize) -> Page {
    let shared = crate::ui::gallery::desk(true);
    let mut p = Page::new(&shared, apps::open(&shared).unwrap());
    p.on = true;
    let i = &mut p.installed;
    i.unseen = 0;
    i.registry = Some(Ok(some(n)));
    i.store = Some(Ok(if n > 5 { vec![store()] } else { vec![] }));
    i.merge();
    p
}

fn number(p: &Page, name: &str) -> u32 {
    let i = &p.installed;
    i.num(i.all.iter().position(|a| a.name == name).expect(name))
}

fn step(p: &mut Page, name: &str, step: Step) {
    let i = &p.installed;
    let app = i.all.iter().find(|a| a.name == name).expect(name).clone();
    *lock(&p.installed.shared.uninstall) = Some(Flow { app, step });
    p.on_event(&Event::QueryDone);
}

fn find(what: What, why: &str, class: Class, mb: u64) -> Find {
    let file = matches!(what, What::Folder(_) | What::File(_));
    Find {
        what,
        why: why.into(),
        class,
        size: file.then_some((mb * MB).max(2048)),
        ticked: class == Class::Sure,
    }
}

const SID: &str = "S-1-5-21-1";

/// 14 finds as Pixel Studio could leave them, or many.
fn finds(n: usize) -> Vec<Find> {
    use Class::{Probably, Sure};
    let folder = |p: &str| What::Folder(PathBuf::from(p));
    let file = |p: &str| What::File(PathBuf::from(p));
    let key = |k: &str| What::Key(Hive::User(SID.into()), k.into());
    let mut all = vec![
        find(
            folder(r"C:\Program Files\Pixel Studio"),
            "Pixel Studio was installed here",
            Sure,
            48,
        ),
        find(
            folder(r"C:\Users\Somebody\AppData\Roaming\Northwind\Pixel Studio"),
            "Data of Pixel Studio, by maker and name",
            Sure,
            186,
        ),
        find(
            folder(r"C:\Users\Somebody\AppData\Local\Pixel Studio"),
            "Has exactly the name of Pixel Studio",
            Sure,
            61,
        ),
        find(
            folder(r"C:\ProgramData\Northwind\Pixel Studio"),
            "Data of Pixel Studio, by maker and name",
            Sure,
            9,
        ),
        find(
            folder(r"C:\Users\Somebody\AppData\Local\Temp\PixelStudio"),
            "Temporary files of Pixel Studio",
            Sure,
            7,
        ),
        find(
            file(r"C:\Users\Somebody\AppData\Local\CrashDumps\PixelStudio.exe.4120.dmp"),
            "Crash report of Pixel Studio",
            Sure,
            1,
        ),
        find(
            file(r"C:\Users\Somebody\Desktop\Pixel Studio.lnk"),
            "Started a program of Pixel Studio that is gone",
            Sure,
            0,
        ),
        find(
            key(r"Software\Northwind\Pixel Studio"),
            "Data of Pixel Studio, by maker and name",
            Sure,
            0,
        ),
        find(
            What::Key(Hive::Machine, r"SOFTWARE\Northwind\Pixel Studio".into()),
            "Data of Pixel Studio, by maker and name",
            Sure,
            0,
        ),
        find(
            What::Value(
                Hive::User(SID.into()),
                r"Software\Microsoft\Windows\CurrentVersion\Run".into(),
                "PixelStudioTray".into(),
            ),
            "Started a program of Pixel Studio that is gone",
            Sure,
            0,
        ),
        find(
            What::Service("PixelStudioUpdate".into()),
            "Started a program of Pixel Studio that is gone",
            Sure,
            0,
        ),
        find(
            folder(r"C:\Users\Somebody\AppData\Local\Pixel Studio Brushes"),
            "Has a similar name",
            Probably,
            96,
        ),
        find(
            folder(r"C:\Program Files\Common Tools\Pixel"),
            "Made by the same company",
            Probably,
            3,
        ),
        find(key(r"Software\Pixel"), "Has a similar name", Probably, 0),
    ];
    for i in all.len()..n {
        let class = if i % 4 == 0 { Probably } else { Sure };
        let what = folder(&format!(
            r"C:\Users\Somebody\AppData\Local\CrashDumps\PixelStudio.exe.{i}.dmp"
        ));
        all.push(find(
            what,
            "Crash report of Pixel Studio",
            class,
            i as u64 % 40 + 1,
        ));
    }
    all.truncate(n);
    if n > 14 {
        all[2].size = None;
    }
    all
}

fn done() -> Outcome {
    let kept = finds(14);
    Outcome {
        files: 5,
        bytes: 303 * MB,
        entries: 4,
        kept: vec![
            (kept[3].what.clone(), "Open in Backup".into()),
            (
                kept[1].what.clone(),
                "Does not fit in the Recycle Bin. Delete it yourself in Explorer.".into(),
            ),
        ],
        backup: Some("1.reg".into()),
    }
}

/// Every picture, for people to look at.
#[test]
#[ignore = "writes pictures to the temp folder"]
fn installed_visual() {
    let contrast = apps::tests::contrast();
    let [(_, light), (_, dark)] = themes();
    let all = [("dark", dark), ("light", light), ("contrast", contrast)];
    let sizes = [
        ("", DEFAULT, 100),
        ("-small", SMALLEST, 100),
        ("-150", SMALLEST, 150),
    ];
    for (theme, t) in &all {
        for (size, dip, zoom) in sizes {
            let shot = |name: &str, p: &mut Page| {
                p.on_event(&Event::Tick);
                let mut front = Front {
                    icons: (0..450).map(|i| ICONS + i).collect(),
                    ..Front::default()
                };
                for cmd in p.commands() {
                    match cmd {
                        Cmd::Ask(d) => front.dialog = Some(d),
                        Cmd::Menu(m) => front.menu = Some(m),
                        _ => {}
                    }
                }
                let front_free = front.dialog.is_none() && front.menu.is_none();
                let name = format!("inst-{name}-{theme}{size}");
                let ui = frame_with(&name, Pages::Apps, p, None, dip, zoom, t, front);
                if front_free && !name.contains("recent") {
                    check(&name, &ui, dip);
                }
            };
            shots(shot);
        }
    }
}

fn shots(shot: impl Fn(&str, &mut Page)) {
    let mut p = page(26);
    shot("list", &mut p);
    p.installed.act(SORT + 3);
    let n = number(&p, "Pixel Studio");
    p.installed.act(ROWS + n);
    p.installed.backups = vec![Backup {
        file: "1".into(),
        app: "Old Tool".into(),
        time: unix_now() - 3 * DAY,
    }];
    shot("open", &mut p);
    p.installed.act(EARLIER);
    p.installed.earlier = rect(600.0, 54.0, 110.0, 28.0);
    shot("earlier", &mut p);
    let mut p = page(5);
    shot("five", &mut p);
    let mut p = page(400);
    p.installed.act(SORT + 2);
    p.installed.scroll.y = 900.0;
    shot("many", &mut p);
    let mut p = page(26);
    for (name, state) in [
        ("missing", "Zip Tool"),
        ("refused", "Password Safe"),
        ("store", "Paint Box"),
        ("long", SOME[7].0),
    ] {
        let n = number(&p, state);
        p.installed.act(ROWS + n);
        p.installed.reveal = Some(ROWS + n);
        shot(name, &mut p);
    }
    p.installed.act(ROWS + number(&p, "Harbor Browser"));
    p.installed.act(UNINSTALL);
    shot("running-ask", &mut p);
    p.installed.search.text = "printer driver".into();
    p.installed.searched();
    shot("none", &mut p);
    let mut p = page(26);
    p.installed.registry = None;
    shot("loading", &mut p);
    p.installed.registry = Some(Err("Windows did not answer.".into()));
    shot("failed", &mut p);

    let mut p = page(26);
    for (name, s) in [
        ("f-preparing", Step::Preparing),
        (
            "f-running",
            Step::Running {
                since: unix_now() - 130,
            },
        ),
        (
            "f-still",
            Step::StillInstalled("Its uninstaller ended with code 5.".into()),
        ),
        (
            "f-cancelled",
            Step::StillInstalled("It was cancelled.".into()),
        ),
        ("f-searching", Step::Searching),
        ("f-nothing", Step::Finds(vec![], Notes::default())),
        ("f-finds", Step::Finds(finds(14), Notes::default())),
        ("f-removing", Step::Removing { done: 3, of: 11 }),
        (
            "f-done",
            Step::Done(Outcome {
                kept: vec![],
                ..done()
            }),
        ),
        ("f-kept", Step::Done(done())),
        (
            "f-failed",
            Step::Failed("Windows does not say who is signed in.".into()),
        ),
    ] {
        step(&mut p, "Pixel Studio", s);
        shot(name, &mut p);
    }
    let notes = Notes {
        restart: true,
        not_searched: vec!["ProgramData".into()],
    };
    step(&mut p, "Pixel Studio", Step::Finds(finds(14), notes));
    p.installed.act(GROUPS + 1);
    p.installed.act(TICKS + 11);
    p.installed.act(FINDS + 1);
    shot("f-finds-open", &mut p);
    p.installed.scroll.y = 420.0;
    shot("f-finds-end", &mut p);
    p.installed.act(REMOVE);
    shot("f-ask", &mut p);
    step(&mut p, SOME[7].0, Step::Searching);
    step(&mut p, SOME[7].0, Step::Finds(finds(600), Notes::default()));
    p.installed.act(GROUPS + 1);
    p.installed.scroll.y = 5000.0;
    shot("f-600", &mut p);
    p.on = false;
    shot("recent", &mut p);
}

/// Everything has a name, lies in the window and does not lie over something else.
fn check(name: &str, ui: &Ui, (w, h): (f32, f32)) {
    for (i, a) in ui.widgets.iter().enumerate() {
        let r = a.rect;
        assert!(!a.name.is_empty(), "{name}: {a:?}");
        assert!(
            r.x >= 0.0 && r.x + r.w <= w && r.y >= 0.0 && r.y + r.h <= h + 0.01,
            "{name}: {a:?}"
        );
        for b in &ui.widgets[i + 1..] {
            assert_ne!(a.id, b.id, "{name}: {a:?}");
            let apart = r.x + r.w <= b.rect.x + 0.01
                || b.rect.x + b.rect.w <= r.x + 0.01
                || r.y + r.h <= b.rect.y + 0.01
                || b.rect.y + b.rect.h <= r.y + 0.01;
            // A check box lies on its row.
            let own = (TICKS..END).contains(&b.id) && a.id == b.id - TICKS + FINDS
                || [GROUP_TICKS, GROUP_TICKS + 1].contains(&b.id)
                    && a.id == b.id - GROUP_TICKS + GROUPS;
            assert!(apart || own, "{name}: {a:?} over {b:?}");
        }
    }
}
