//! All on made-up apps: nothing here is installed, uninstalled, started or removed.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;

use super::*;
use crate::control::{Job, Report};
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
        named: true,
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

/// For the film: the page with these apps. Like every page in a test it only notes its orders.
pub(in crate::ui) fn played(shared: &Arc<Shared>, apps: Vec<App>) -> Box<dyn Screen> {
    let mut p = Page::new(shared, apps::open(shared).unwrap());
    p.on = true;
    p.installed.registry = Some(Ok(apps));
    p.installed.store = Some(Ok(vec![]));
    p.installed.merge();
    Box::new(p)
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

fn act(p: &mut Page, a: u32) {
    assert!(p.on_event(&Event::Action(a)));
}

fn press(p: &mut Page, vk: VIRTUAL_KEY) -> bool {
    let used = p.on_event(&Event::Key {
        vk: vk.0,
        ctrl: false,
        shift: false,
    });
    // As the window does after the next frame.
    let grab = p.grab.take().or(p.installed.grab.take().map(|g| g.0));
    if let Some(id) = grab {
        p.on_event(&Event::Focus(Some(id)));
    }
    used
}

fn dialog(p: &mut Page) -> Option<Dialog> {
    p.commands().into_iter().find_map(|c| match c {
        Cmd::Ask(d) => Some(d),
        _ => None,
    })
}

fn answer(p: &mut Page, tag: u32, button: u8) {
    p.on_event(&Event::Answer {
        tag,
        button,
        checked: false,
    });
}

fn names(p: &Page) -> Vec<&str> {
    let i = &p.installed;
    i.lines.iter().map(|l| i.all[*l].name.as_str()).collect()
}

/// A list in which nothing runs.
fn idle(n: usize) -> Page {
    let p = page(n);
    lock(&p.installed.shared.live).procs.clear();
    p
}

fn uninstall(p: &mut Page, name: &str, button: u32) {
    let n = number(p, name);
    act(p, ROWS + n);
    act(p, button);
}

#[test]
fn an_app_is_found_by_search_and_order() {
    let mut p = page(26);
    assert_eq!(names(&p)[..2], ["Backup", "Chatter"]);
    let column = |s: Sort| SORT + Sort::ALL.iter().position(|x| *x == s).unwrap() as u32;
    act(&mut p, column(Sort::Size));
    assert_eq!(names(&p)[..2], ["Race Track 4", "Dungeon of Echoes"]);
    assert_eq!(names(&p)[25..], ["Field Notes", "Font Pack"], "not known");
    act(&mut p, column(Sort::Size));
    assert_eq!(names(&p)[0], "Zip Tool");
    assert_eq!(
        names(&p)[26],
        "Font Pack",
        "not known is at the end either way"
    );
    // Never seen running is longer ago than any day; without a folder nobody can tell.
    act(&mut p, column(Sort::Used));
    assert_eq!(names(&p)[0], "Printer Monitor");
    assert_eq!(names(&p)[3], "Tax 2025");
    assert_eq!(names(&p)[26], "Font Pack");
    act(&mut p, column(Sort::Installed));
    assert_eq!(names(&p)[0], "Field Notes");

    p.on_event(&Event::Focus(Some(SEARCH_ID)));
    for c in "LITWARE".chars() {
        assert!(p.on_event(&Event::Char(c)));
    }
    assert_eq!(names(&p).len(), 3, "by its publisher too");
    assert!(press(&mut p, VK_ESCAPE));
    assert_eq!(names(&p).len(), 27);
    assert!(!press(&mut p, VK_ESCAPE), "for the panel");
}

#[test]
fn an_uninstallation_begins_after_what_has_to_be_asked() {
    // Nothing would be lost at once: its own uninstaller asks.
    let mut p = idle(26);
    uninstall(&mut p, "Pixel Studio", UNINSTALL);
    assert!(dialog(&mut p).is_none());
    let [Order::Begin(a, false)] = &orders()[..] else {
        panic!("not begun")
    };
    assert_eq!(a.name, "Pixel Studio");

    // Windows removes a Store app without another word.
    uninstall(&mut p, "Paint Box", UNINSTALL);
    let d = dialog(&mut p).expect("no question");
    assert_eq!((d.owner, d.title.as_str()), (OWNER, "Uninstall Paint Box?"));
    answer(&mut p, d.tag, 0);
    answer(&mut p, d.tag, 1);
    assert_eq!(orders(), [], "cancelled is over");
    act(&mut p, UNINSTALL);
    answer(&mut p, d.tag, 1);
    assert!(matches!(&orders()[..], [Order::Begin(_, false)]));

    uninstall(&mut p, "Zip Tool", FORCE);
    assert!(matches!(&orders()[..], [Order::Begin(_, true)]));
}

#[test]
fn a_running_app_is_ended_first_or_not_at_all() {
    let mut p = page(26);
    let (tx, jobs) = std::sync::mpsc::channel();
    p.installed.shared.control.set(tx).unwrap();
    let asked = |p: &mut Page| {
        act(p, UNINSTALL);
        let d = dialog(p).expect("no question");
        assert_eq!(d.title, "Harbor Browser is running");
        answer(p, d.tag, 2);
        assert_eq!(orders(), [], "it has not ended yet");
        match jobs.try_recv() {
            Ok(Job::Asked(id, job)) if matches!(*job, Job::Kill { only: None, .. }) => id,
            _ => panic!("not ended"),
        }
    };
    let n = number(&p, "Harbor Browser");
    act(&mut p, ROWS + n);
    let id = asked(&mut p);
    let failed = Report {
        failed: vec![(4, "Access is denied".into())],
        ..Report::default()
    };
    assert!(p.on_reply(id, Reply::Action(failed)));
    assert_eq!(orders(), []);
    assert!(p.installed.message.contains("Access is denied"));
    let id = asked(&mut p);
    assert!(p.on_reply(id, Reply::Action(Report::default())));
    assert!(matches!(&orders()[..], [Order::Begin(..)]));
    // "Uninstall anyway".
    act(&mut p, UNINSTALL);
    answer(&mut p, ASK_RUNNING, 1);
    assert!(matches!(&orders()[..], [Order::Begin(..)]) && jobs.try_recv().is_err());
}

#[test]
fn only_what_is_ticked_goes_and_only_after_a_yes() {
    let mut p = idle(26);
    step(&mut p, "Pixel Studio", Step::Searching);
    step(
        &mut p,
        "Pixel Studio",
        Step::Finds(finds(14), Notes::default()),
    );
    assert!(!p.installed.unsure, "folded");
    act(&mut p, TICKS + 1);
    act(&mut p, TICKS + 11);
    act(&mut p, REMOVE);
    let d = dialog(&mut p).expect("no question");
    assert_eq!(d.title, "Remove 11 things of Pixel Studio?");
    assert!(d
        .text
        .starts_with("One of them may belong to another app: Pixel Studio Brushes."));
    assert!(
        d.text
            .contains("7 files and folders go to the Recycle Bin (222 MB)."),
        "{}",
        d.text
    );
    answer(&mut p, d.tag, 0);
    assert_eq!(orders(), []);
    // The window was closed meanwhile: the ticks are as the user left them.
    let shared = p.installed.shared.clone();
    let mut p = Page::new(&shared, apps::open(&shared).unwrap());
    assert!(p.on, "it is shown at once");
    act(&mut p, REMOVE);
    answer(&mut p, ASK_REMOVE, 1);
    p.commands();
    let [Order::Remove(what)] = &orders()[..] else {
        panic!("nothing removed")
    };
    let all = finds(14);
    let want: Vec<What> = (0..12)
        .filter(|i| *i != 1)
        .map(|i| all[i].what.clone())
        .collect();
    assert_eq!(*what, want);
    // A whole group, and none at all.
    act(&mut p, GROUP_TICKS);
    assert_eq!(p.installed.flow, *lock(&shared.uninstall));
    act(&mut p, GROUP_TICKS);
    act(&mut p, TICKS + 11);
    act(&mut p, REMOVE);
    assert!(dialog(&mut p).is_none(), "nothing is ticked");
    act(&mut p, BACK);
    assert_eq!(orders(), [Order::Close]);
}

#[test]
fn every_step_has_a_way_on() {
    let mut p = idle(26);
    let name = "Pixel Studio";
    let has = |p: &Page, id: u32| {
        p.installed
            .items()
            .iter()
            .any(|i| i.1.iter().any(|x| x.has(id)))
    };
    step(&mut p, name, Step::Running { since: 0 });
    act(&mut p, STOP);
    assert_eq!(orders(), [Order::StopWaiting]);
    let shared = p.installed.shared.clone();
    let no_force = |on| shared.uninstall_ctl.no_force.store(on, SeqCst);
    no_force(true);
    step(
        &mut p,
        name,
        Step::StillInstalled("It was cancelled.".into()),
    );
    assert!(has(&p, AGAIN) && has(&p, BACK) && !has(&p, FORCE));
    no_force(false);
    step(&mut p, name, Step::Searching);
    step(
        &mut p,
        name,
        Step::StillInstalled("Its uninstaller ended with code 5.".into()),
    );
    assert!(has(&p, FORCE));
    act(&mut p, FORCE);
    assert!(matches!(&orders()[..], [Order::Begin(_, true)]));
    // One whose uninstaller is gone has only that way, also at the next try.
    let failed = || Step::Failed("It did not work.".into());
    step(&mut p, name, failed());
    act(&mut p, AGAIN);
    assert!(matches!(
        &orders()[..],
        [Order::Close, Order::Begin(_, false)]
    ));
    step(&mut p, "Zip Tool", failed());
    act(&mut p, AGAIN);
    assert!(matches!(
        &orders()[..],
        [Order::Close, Order::Begin(_, true)]
    ));
    step(&mut p, name, Step::Done(done()));
    act(&mut p, KEPT_AGAIN);
    assert!(matches!(&orders()[..], [Order::Remove(what)] if what.len() == 2));
    act(&mut p, PUT_BACK);
    let id = p.installed.asked.last().unwrap().0;
    assert!(p.on_reply(id, Reply::System(Answer::Done(Ok(())))));
    assert!(!has(&p, PUT_BACK) && p.installed.message.contains("are back"));
    step(&mut p, name, Step::Finds(vec![], Notes::default()));
    assert!(has(&p, BACK));
    // Over: the list is read again.
    p.installed.asked.clear();
    *lock(&p.installed.shared.uninstall) = None;
    assert!(p.on_event(&Event::QueryDone));
    assert!(p.installed.asked.iter().any(|a| a.1 == Ask::Registry));
}

#[test]
fn everything_is_reached_by_keys() {
    let mut p = idle(26);
    p.on_event(&Event::Focus(Some(TAB + 1)));
    assert!(press(&mut p, VK_LEFT) && !p.on);
    assert!(press(&mut p, VK_RIGHT) && p.on);
    p.on_event(&Event::Focus(Some(SEARCH_ID)));
    assert!(press(&mut p, VK_DOWN));
    assert_eq!(p.installed.focus, Some(ROWS + number(&p, "Backup")));
    assert!(press(&mut p, VK_DOWN) && press(&mut p, VK_END));
    assert_eq!(p.installed.focus, Some(ROWS + number(&p, "Zip Tool")));

    step(
        &mut p,
        "Pixel Studio",
        Step::Finds(finds(14), Notes::default()),
    );
    p.on_event(&Event::Focus(None));
    assert!(press(&mut p, VK_DOWN));
    assert_eq!(p.installed.focus, Some(FINDS + 1), "the largest first");
    assert!(press(&mut p, VK_SPACE));
    assert!(!p
        .installed
        .flow
        .as_ref()
        .is_some_and(|f| { matches!(&f.step, Step::Finds(all, _) if all[1].ticked) }));
    assert!(press(&mut p, VK_END));
    assert_eq!(
        p.installed.focus,
        Some(GROUPS + 1),
        "the ones that are folded"
    );
    act(&mut p, GROUPS + 1);
    assert!(press(&mut p, VK_DOWN));
    assert_eq!(p.installed.focus, Some(FINDS + 11));
}

#[test]
fn a_thing_is_told_by_what_and_where_it_is() {
    let a = app(SOME[1]);
    let place = |w: &What| words::describe(&a, w).place;
    let all = finds(14);
    let want = [
        r"C:\Program Files\Pixel Studio",
        r"AppData\Roaming\Northwind\Pixel Studio",
        r"Desktop\Pixel Studio.lnk",
        r"Registry, Software\Northwind\Pixel Studio",
        "Service PixelStudioUpdate",
    ];
    for (i, want) in [0, 1, 6, 7, 10].into_iter().zip(want) {
        assert_eq!(place(&all[i].what), want);
    }
    let menu = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Pixel\Pixel.lnk";
    assert_eq!(place(&What::File(menu.into())), r"Start menu\Pixel.lnk");
    // Letters that get longer in lower case.
    let odd = r"C:\Users\\u{130}\u{130}\AppData\Local\\u{130}".replace("\\u{130}", "\u{130}");
    assert_eq!(place(&What::Folder(odd.into())), "AppData\\Local\\\u{130}");
    // Its own entry has its name, not that of the key, and says that it was not uninstalled.
    let (hive, key) = a.entry("").unwrap();
    let own = What::Key(hive, key);
    assert_eq!(words::describe(&a, &own).name, "Pixel Studio");
    assert!(words::forced(&a, &[find(own, "", Class::Sure, 0)]));
    assert!(!words::forced(&a, &all));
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
        not_searched: vec![r"C:\ProgramData could not be read".into()],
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
