use super::*;
use crate::recorder::test_dir;

fn meta(path: &str) -> AppMeta {
    AppMeta {
        path: path.into(),
        ..AppMeta::default()
    }
}

/// With nothing beside the program.
fn of(path: &str, records: &Records) -> Option<Why> {
    known(&meta(path), records, &|_| false)
}

fn by_windows(paths: &[&str]) -> Records {
    Records {
        exes: paths.iter().map(|p| fold(p)).collect(),
        ..Records::default()
    }
}

#[test]
fn windows_knows_a_program_by_its_path_or_package() {
    let mut r = by_windows(&[r"Z:\REPO\REPO.exe"]);
    assert_eq!(of(r"z:\repo\Repo.EXE", &r), Some(Why::Windows));
    // Only this one: what is beside it can be anything.
    assert_eq!(of(r"Z:\REPO\other.exe", &r), None);
    r.packages.insert("maker.game_55nm5eh3cm0pr".into());
    let mut store = meta(r"C:\Program Files\WindowsApps\Maker.Game_1_x64__55nm5eh3cm0pr\a.exe");
    assert_eq!(known(&store, &r, &|_| false), None);
    store.package = "Maker.Game_55nm5eh3cm0pr".into();
    assert_eq!(known(&store, &r, &|_| false), Some(Why::Windows));
}

#[test]
fn a_store_knows_what_it_has_installed() {
    let mut r = Records::default();
    r.add(Some(r"D:\Epic\Harbor\".into()), Why::Epic);
    r.add(Some("D:/Riot Games/VALORANT/live".into()), Why::Riot);
    r.add(Some("D:/Riot Games/Riot Client".into()), Why::Riot);
    // A whole drive, and what is no folder at all.
    for bad in [r"D:\", "D:", "", "games", "/"] {
        r.add(Some(bad.into()), Why::Gog);
    }
    r.add(None, Why::Gog);
    assert_eq!(r.folders.len(), 2);
    for (path, why) in [
        (r"d:\epic\harbor\Bin\harbor.exe", Some(Why::Epic)),
        (r"D:\Epic\Harbor Two\harbor.exe", None),
        (
            r"D:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe",
            Some(Why::Riot),
        ),
        (r"D:\Riot Games\Riot Client\RiotClientServices.exe", None),
        (
            r"D:\Epic\Harbor\EasyAntiCheat\EasyAntiCheat_EOS_Setup.exe",
            None,
        ),
        (r"D:\Epic\Harbor\start_protected_game.exe", None),
        (r"D:\Epic\Harbor\UnityCrashHandler64.exe", None),
        (r"D:\Epic\Harbor\Harbor Launcher.exe", None),
        // The word alone is no crash reporter.
        (r"D:\Epic\Harbor\CrashBandicoot.exe", Some(Why::Epic)),
    ] {
        assert_eq!(of(path, &r), why, "{path}");
    }
}

#[test]
fn the_files_beside_a_program_say_what_it_is() {
    let with = |path: &str, file: &str| known(&meta(path), &Records::default(), &|f| f == file);
    let xbox = r"E:\XboxGames\Harbor\Content\Bin\WinGDK\harbor.exe";
    for dir in [r"Content\Bin\WinGDK", "Content", ""] {
        let config = format!(r"E:\XboxGames\Harbor\{dir}\MicrosoftGame.config");
        let config = config.replace(r"\\", r"\");
        assert_eq!(with(xbox, &config), Some(Why::Xbox), "{config}");
    }
    // Above the folder of the game, or above one that nobody has named, it is of something else.
    let above = r"E:\XboxGames\MicrosoftGame.config";
    assert_eq!(with(xbox, above), None);
    let own = r"D:\Tools\Any\MicrosoftGame.config";
    assert_eq!(with(r"D:\Tools\Any\a.exe", own), Some(Why::Xbox));
    assert_eq!(with(r"D:\Tools\Any\bin\a.exe", own), None);

    let unity = r"D:\Peak\UnityPlayer.dll";
    assert_eq!(with(r"D:\Peak\peak.exe", unity), Some(Why::Engine));
    assert_eq!(with(r"D:\Peak\UnityCrashHandler64.exe", unity), None);
    let none = Records::default();
    let unreal = r"D:\A\Binaries\Win64\A-Win64-Shipping.exe";
    assert_eq!(of(unreal, &none), Some(Why::Engine));
    let reporter = r"D:\A\Binaries\Win64\CrashReportClient-Win64-Shipping.exe";
    assert_eq!(of(reporter, &none), None);
}

#[test]
fn steam_sells_tools_too() {
    let none = Records::default();
    for (path, why) in [
        (
            r"D:\SteamLibrary\steamapps\common\Dota\dota.exe",
            Some(Why::Steam),
        ),
        (
            r"D:\S\SteamApps\Common\3DMark\bin\x64\3DMark.exe",
            Some(Why::Steam),
        ),
        (
            r"D:\S\steamapps\common\wallpaper_engine\wallpaper64.exe",
            None,
        ),
        (
            r"D:\S\steamapps\common\SteamVR\bin\win64\vrmonitor.exe",
            None,
        ),
        (r"D:\S\steamapps\common\Blender\blender.exe", None),
        (r"D:\S\steamapps\common\Dota\GameLauncher.exe", None),
        // No game has its program there.
        (r"D:\S\steamapps\common\tool.exe", None),
        (r"C:\Program Files (x86)\Steam\steam.exe", None),
    ] {
        assert_eq!(of(path, &none), why, "{path}");
    }
    assert!(!Why::Steam.sure() && !Why::Engine.sure());
}

#[test]
fn the_surest_answer_comes_first() {
    let path = r"D:\S\steamapps\common\Forza\forza.exe";
    let there = |_: &str| true;
    let mut r = Records::default();
    assert_eq!(known(&meta(path), &r, &there), Some(Why::Xbox));
    r.add(Some(r"D:\S\steamapps\common\Forza".into()), Why::Epic);
    assert_eq!(known(&meta(path), &r, &there), Some(Why::Epic));
    r.exes.insert(fold(path));
    assert_eq!(known(&meta(path), &r, &there), Some(Why::Windows));
    // Windows means this very program, also when its name is that of a launcher.
    let launcher = r"D:\S\steamapps\common\Forza\Launcher.exe";
    assert_eq!(of(launcher, &by_windows(&[launcher])), Some(Why::Windows));
    // A browser, or a tool, is none, whoever says so.
    for no in [
        r"C:\Helium\chrome.exe",
        r"D:\S\steamapps\common\wallpaper_engine\wallpaper64.exe",
    ] {
        assert_eq!(known(&meta(no), &by_windows(&[no]), &there), None, "{no}");
    }
}

#[test]
fn the_records_of_stores_are_read() {
    let item = |kinds: &str| {
        format!(
            r#"{{"FormatVersion":0,"InstallLocation":"D:\\Epic\\Harbor","AppCategories":[{kinds}]}}"#
        )
    };
    let games = item(r#""public","games","applications""#);
    assert_eq!(epic(&games).as_deref(), Some(r"D:\Epic\Harbor"));
    for bad in [
        &item(r#""public","engines""#),
        &item("7"),
        &item(""),
        &games[..40],
        "",
        "[]",
        r#"{"AppCategories":"games","InstallLocation":"D:\\a"}"#,
        r#"{"AppCategories":["games"],"InstallLocation":7}"#,
    ] {
        assert_eq!(epic(bad), None, "{bad}");
    }
    let yaml = "locale_data:\n    a: b\nproduct_install_full_path: \"D:/Riot Games/V/live\"\nx: y";
    assert_eq!(riot(yaml).as_deref(), Some("D:/Riot Games/V/live"));
    assert_eq!(riot("  product_install_full_path: x\nproduct"), None);

    let dir = test_dir("known-files");
    std::fs::write(dir.join("a.item"), &games).unwrap();
    std::fs::write(dir.join("b.txt"), &games).unwrap();
    std::fs::write(dir.join("c.item"), [0xff, 0xfe, 0]).unwrap();
    std::fs::create_dir(dir.join("d.item")).unwrap();
    assert_eq!(texts(&dir, &|n| n.ends_with(".item")), [games]);
    assert!(texts(&dir.join("none"), &|_| true).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A key that is gone at the end, also after a failure.
struct Key(String);

impl Key {
    fn new(name: &str) -> Key {
        let pid = std::process::id();
        let key = Key(format!(r"Software\Task Control Test {pid} {name}"));
        reg::create(Root::User, &key.0, true).unwrap();
        key
    }

    fn game(&self, name: &str) -> String {
        let key = format!(r"{}\{name}", self.0);
        reg::create(Root::User, &key, true).unwrap();
        key
    }

    fn exe(&self, name: &str, path: &str) {
        let key = self.game(name);
        reg::set_number(Root::User, &key, "Type", 1).unwrap();
        reg::set_text(Root::User, &key, "MatchedExeFullPath", path).unwrap();
    }

    fn records(&self) -> Records {
        Records {
            place: Some((Root::User, self.0.clone())),
            ..Records::default()
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        let _ = reg::delete_key(Root::User, &self.0);
    }
}

#[test]
fn damaged_entries_of_windows_mean_nothing() {
    let key = Key::new("known-bad");
    let u = Root::User;
    key.exe("good", r"D:\A\a.exe");
    key.exe("relative", "a.exe");
    key.exe("empty", "");
    let number = key.game("number");
    reg::set_number(u, &number, "Type", 1).unwrap();
    reg::set_number(u, &number, "MatchedExeFullPath", 7).unwrap();
    let kind = key.game("kind");
    reg::set_text(u, &kind, "Type", "1").unwrap();
    reg::set_text(u, &kind, "MatchedExeFullPath", r"D:\B\b.exe").unwrap();
    // As Windows has it for a game that it only knows by the name of a folder.
    let parent = key.game("parent");
    reg::set_number(u, &parent, "Type", 1).unwrap();
    reg::set_text(u, &parent, "ExeParentDirectory", "Battlefield").unwrap();
    for (i, id) in [
        "P~Maker.Game_abc!Game",
        "Maker.Game_x!Game",
        "P~!Game",
        "P~x",
        "",
    ]
    .iter()
    .enumerate()
    {
        let store = key.game(&format!("store{i}"));
        reg::set_number(u, &store, "Type", 2).unwrap();
        reg::set_text(u, &store, "UtmItemId", id).unwrap();
    }
    key.game("bare");
    let mut r = key.records();
    r.read_windows();
    assert_eq!(r.exes, HashSet::from([fold(r"D:\A\a.exe")]));
    assert_eq!(r.packages, HashSet::from(["maker.game_abc".to_string()]));

    let gog = key.game("gog");
    reg::set_text(u, &key.game(r"gog\1"), "path", r"D:\GOG\Harbor").unwrap();
    reg::set_number(u, &key.game(r"gog\2"), "path", 1).unwrap();
    r.read_gog(u, &gog);
    assert_eq!(r.folders, [(r"D:\GOG\Harbor".to_string(), Why::Gog)]);

    let mut none = Records {
        place: Some((u, format!(r"{}\none", key.0))),
        ..Records::default()
    };
    none.read_windows();
    assert!(none.exes.is_empty());
}

#[test]
fn the_list_is_read_again_only_when_it_has_changed() {
    let key = Key::new("known-new");
    key.exe("a", r"D:\A\a.exe");
    let mut r = key.records();
    r.read_windows();
    assert_eq!(of(r"D:\A\a.exe", &r), Some(Why::Windows));
    // Windows makes the key first and its values a moment later, which does not change the list.
    let late = key.game("b");
    r.read_windows();
    assert_eq!(of(r"D:\B\b.exe", &r), None);
    key.exe("b", r"D:\B\b.exe");
    r.read_windows();
    assert_eq!(of(r"D:\B\b.exe", &r), Some(Why::Windows));
    // Once that has settled, nothing is read.
    r.read = u64::MAX;
    reg::set_text(Root::User, &late, "MatchedExeFullPath", r"D:\C\c.exe").unwrap();
    r.read_windows();
    assert_eq!(of(r"D:\C\c.exe", &r), None);
    std::thread::sleep(std::time::Duration::from_millis(30));
    key.game("d");
    r.read_windows();
    assert_eq!(of(r"D:\C\c.exe", &r), Some(Why::Windows));
}

#[test]
fn a_very_long_list_is_cut() {
    let key = Key::new("known-long");
    for i in 0..MOST + 5 {
        key.game(&format!("{i:05}"));
    }
    key.exe("00001", r"D:\A\a.exe");
    key.exe("99999", r"D:\Z\z.exe");
    let mut r = key.records();
    let begin = std::time::Instant::now();
    r.read_windows();
    println!("{:?}", begin.elapsed());
    assert_eq!(r.exes, HashSet::from([fold(r"D:\A\a.exe")]));
}

/// The whole way: asked by the sampler, answered by the control thread.
#[test]
fn a_game_that_windows_adds_after_its_start() {
    let key = Key::new("known-later");
    let s = Shared::new(None);
    let path = r"D:\A\a.exe";
    let app = lock(&s.apps).intern(path);
    // Without the control thread nobody would answer.
    assert!(!ask(&s, app, true));
    let (tx, jobs) = std::sync::mpsc::channel();
    s.control.set(tx).unwrap();
    *lock(&s.known.records) = key.records();
    let answer = || {
        assert!(ask(&s, app, false));
        // One question at a time.
        assert!(!ask(&s, app, false));
        let Ok(Job::Game(app, fresh)) = jobs.try_recv() else {
            panic!("no question");
        };
        look(&s, app, fresh);
        said(&s, app)
    };
    assert_eq!(said(&s, app), None);
    assert_eq!(answer(), Some(None));
    key.exe("a", path);
    assert_eq!(answer(), Some(Some(Why::Windows)));
    // What was found beside it stays when only the list of Windows is read.
    let unity = lock(&s.apps).intern(r"D:\B\b.exe");
    lock(&s.known.said).insert(unity, Some(Why::Engine));
    look(&s, unity, false);
    assert_eq!(said(&s, unity), Some(Some(Why::Engine)));
}

/// What it says about this PC. It only reads.
#[test]
#[ignore = "about this PC"]
fn games_on_this_pc() {
    use crate::sample::nt::Snapshot;
    let mut r = Records::default();
    let begin = std::time::Instant::now();
    r.read_all();
    println!(
        "read in {:?} from {:?}",
        begin.elapsed(),
        r.place.as_ref().map(|p| p.0)
    );
    println!("stores: {:?}\npackages: {:?}", r.folders, r.packages);
    let there = |path: &str| open::look(path).is_ok();
    println!("\n-- the list of Windows");
    let mut paths: Vec<_> = r.exes.iter().map(|p| String::from_utf16_lossy(p)).collect();
    paths.sort();
    let without = Records::default();
    for path in &paths {
        let by = |r| known(&meta(path), r, &there);
        println!("{:?}, else {:?}: {path}", by(&r), by(&without));
    }
    println!("\n-- running with a window");
    let windows = crate::apps::windows_now();
    let mut snap = Snapshot::default();
    let mut running: Vec<_> = snap
        .take()
        .unwrap()
        .iter()
        .filter(|p| windows.contains_key(&p.key.pid))
        .filter_map(|p| crate::uninstall::run::image(p.key.pid))
        .collect();
    running.sort();
    running.dedup();
    for path in running {
        let facts = crate::facts::read(&path);
        let meta = AppMeta {
            sign: facts.sign,
            signer: facts.signer,
            package: facts.package,
            ..meta(&path)
        };
        println!("{:?}: {path}", known(&meta, &r, &there));
    }
}
