//! Finds texts that are cut or lie over each other in another language, though not in English. The
//! pictures of all screens are drawn for that and looked at here instead of being saved.
//!
//! What it cannot see: a paragraph that leaves its card at the bottom, unless another text is there,
//! and a text over an icon or an edge.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::lang::tests::{in_english, OUTSIDE};
use crate::ui::gfx::testutil::{out_dir, within, Drawn};
use crate::ui::gfx::Gfx;

/// Every text has to fit. Turn it off to only list what does not.
const ALL_FIT: bool = true;

/// The file that a run with pictures writes what it finds to, instead of the pictures.
const FOUND: &str = "TASKCONTROL_FIT";
/// The folder for the list, if not that of the pictures.
const LIST: &str = "TASKCONTROL_OUT";

#[derive(Clone, PartialEq, Debug)]
pub struct Misfit {
    /// `cut` or `over`, what is under another text.
    kind: &'static str,
    from: String,
    /// The same in every language. Numbers are left out: some change from run to run.
    english: String,
    shown: String,
    need: f32,
    room: f32,
}

/// Keeps in `g` what does not fit in the frame it is about to draw.
pub fn look(g: &mut Gfx) {
    if std::env::var_os(FOUND).is_some() {
        let texts = g.texts();
        g.misfits = misfits(&texts);
    }
}

/// True: this run is not for pictures, and what was found is in the file.
pub fn write(picture: &Path, found: &[Misfit]) -> bool {
    let Some(file) = std::env::var_os(FOUND) else {
        return false;
    };
    let picture = picture.file_stem().unwrap().to_string_lossy();
    let mut out = String::new();
    for m in found {
        let line = |s: &str| s.replace(['\n', '\t'], " ");
        let (english, shown) = (line(&m.english), line(&m.shown));
        let (kind, from, need, room) = (m.kind, &m.from, m.need, m.room);
        let _ = writeln!(
            out,
            "{kind}\t{from}\t{english}\t{picture}\t{shown}\t{need:.0}\t{room:.0}"
        );
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file);
    // In one piece: other tests write to it at the same time.
    file.unwrap().write_all(out.as_bytes()).unwrap();
    true
}

fn misfits(texts: &[Drawn]) -> Vec<Misfit> {
    let ours: Vec<_> = texts.iter().map(|d| in_english(&d.text)).collect();
    // In English nothing tells ours from data, and nothing has to: it is only compared with.
    let english = crate::lang::now() == crate::lang::Lang::English;
    let mut out = Vec::new();
    let mut add = |kind, d: &Drawn, english: String, shown: String, need: f32, room: f32| {
        out.push(Misfit {
            kind,
            from: format!("{}:{}", d.from.file().replace('\\', "/"), d.from.line()),
            english: english.chars().filter(|c| !c.is_ascii_digit()).collect(),
            shown,
            need,
            room,
        });
    };
    for (i, a) in texts.iter().enumerate() {
        let in_english = |i: usize| ours[i].clone().unwrap_or_else(|| texts[i].text.clone());
        if a.cut && (english || ours[i].is_some()) {
            add("cut", a, in_english(i), a.text.clone(), a.need, a.room);
        }
        for (j, b) in texts.iter().enumerate().skip(i + 1) {
            let both = [
                a.seen[0].max(b.seen[0]),
                a.seen[1].max(b.seen[1]),
                a.seen[2].min(b.seen[2]),
                a.seen[3].min(b.seen[3]),
            ];
            // Letters fill less than their line, and a box of text may touch the next.
            if both[2] - both[0] < 2.0 || both[3] - both[1] < 3.0 {
                continue;
            }
            let between = |(n, r): &(usize, [f32; 4])| *n < b.order && within(both, *r);
            let hidden = a.over.iter().any(between);
            if hidden || !(english || ours[i].is_some() || ours[j].is_some()) {
                continue;
            }
            let names = format!("{} | {}", in_english(i), in_english(j));
            let shown = format!("{} | {}", a.text, b.text);
            add(
                "over",
                b,
                names,
                shown,
                both[2] - both[0],
                both[3] - both[1],
            );
        }
    }
    out
}

/// What a run found: the kind, the place in the code and the English text, with the rest of the line
/// for each picture.
type Found = BTreeMap<[String; 3], Vec<[String; 4]>>;

fn read(text: &str) -> Found {
    let mut out = Found::new();
    for line in text.lines() {
        let mut parts = line.split('\t').map(String::from);
        let mut next = || parts.next().unwrap();
        let key = [next(), next(), next()];
        out.entry(key)
            .or_default()
            .push([next(), next(), next(), next()]);
    }
    out
}

/// Draws all pictures in `lang`. Also says which of the tests that do failed.
fn run(lang: &str, tests: &[String]) -> (Found, Vec<String>) {
    let file = out_dir().join(format!("fit-{lang}.tsv"));
    let _ = std::fs::remove_file(&file);
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--test-threads", "4"])
        .args(tests)
        .env(OUTSIDE, lang)
        .env(FOUND, &file)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let failed = said
        .lines()
        .filter_map(|l| l.strip_prefix("test ")?.strip_suffix(" ... FAILED"));
    let failed = failed.map(String::from).collect();
    (read(&std::fs::read_to_string(&file).unwrap()), failed)
}

/// The tests that save pictures, which is all they do.
fn picture_tests() -> Vec<String> {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--list", "--ignored"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&out.stdout);
    let names = list.lines().filter_map(|l| l.strip_suffix(": test"));
    let names = names.filter(|n| n.starts_with("ui::") && n.ends_with("_visual"));
    names.map(String::from).collect()
}

/// In the language `Long` and in all that people can choose, or only in the one that
/// `TASKCONTROL_LANG` says.
#[test]
#[ignore = "draws every picture in every language; opens a window that is not shown"]
fn every_text_fits() {
    let one = std::env::var(OUTSIDE).ok();
    let langs = one.map_or(vec!["long".into(), "de".into(), "es".into()], |l| vec![l]);
    let tests = picture_tests();
    assert!(tests.len() > 30, "{tests:?}");
    let (english, failed) = run("en", &tests);
    assert!(failed.is_empty(), "in English: {failed:?}");
    let (tests, english) = (&tests, &english);
    // At the same time, each in a process of its own.
    let lists: Vec<_> = std::thread::scope(|s| {
        let all: Vec<_> = langs
            .iter()
            .map(|l| s.spawn(move || compare(l, tests, english)))
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    if ALL_FIT {
        let bad: Vec<_> = lists.into_iter().flatten().collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}

/// Writes the list of what does not fit in `lang` though it does in English. Returns it, if there is
/// anything.
fn compare(lang: &str, tests: &[String], english: &Found) -> Option<String> {
    let (other, failed) = run(lang, tests);
    let mut files = BTreeMap::<&str, Vec<String>>::new();
    let mut kinds = BTreeMap::<&str, usize>::new();
    for ([kind, from, text], seen) in &other {
        let known = english.get(&[kind.clone(), from.clone(), text.clone()]);
        let known: BTreeSet<_> = known.into_iter().flatten().map(|s| &s[0]).collect();
        let new: Vec<_> = seen.iter().filter(|s| !known.contains(&s[0])).collect();
        // The worst of them.
        let lack = |s: &&&[String; 4]| {
            let number = |s: &str| s.parse::<i32>().unwrap();
            number(&s[2]) - number(&s[3])
        };
        let Some(worst) = new.iter().max_by_key(lack) else {
            continue;
        };
        let [picture, shown, need, room] = worst;
        *kinds.entry(kind).or_default() += 1;
        let file = files.entry(from.split(':').next().unwrap()).or_default();
        file.push(match kind.as_str() {
            "cut" => format!("  cut   {from}  {need} in {room}  {shown:?}  ({picture})"),
            _ => format!("  over  {from}  {need} x {room}  {shown:?}  ({picture})"),
        });
    }
    let count = |file: &Vec<String>| std::cmp::Reverse(file.len());
    let mut files: Vec<_> = files.into_iter().collect();
    files.sort_by_key(|f| count(&f.1));
    let all: usize = kinds.values().sum();
    let mut list = format!("{all} places do not fit in `{lang}`: {kinds:?}\n");
    if !failed.is_empty() {
        let _ = writeln!(
            list,
            "These tests failed, so what they show is not all here: {failed:?}"
        );
    }
    for (file, places) in &files {
        let _ = writeln!(list, "\n{file}: {}\n{}", places.len(), places.join("\n"));
    }
    let dir = std::env::var_os(LIST).map_or_else(out_dir, Into::into);
    let path = dir.join(format!("fit-{lang}.txt"));
    std::fs::write(&path, &list).unwrap();
    println!("{}", list.lines().next().unwrap());
    println!("{}", path.display());
    (all > 0 || !failed.is_empty()).then_some(list)
}

#[test]
fn what_does_not_fit_is_found() {
    use crate::lang::{within as speaking, Lang};
    use crate::ui::gfx::Align;
    use crate::ui::kit::{font, rect};
    use crate::ui::theme::Color;
    let ink = Color(0xFF00_0000);
    // A label of ours in `w` DIPs, the name of an app that is cut, and what lies beside the label.
    let kinds = |lang, w: f32, beside: f32, hidden: bool| {
        speaking(lang, || {
            let mut g = Gfx::offscreen(400, 300, 96.0).unwrap();
            g.begin(Color(0xFFFF_FFFF));
            let f = font(13, 400);
            g.text(
                t!("Page Down"),
                rect(10.0, 10.0, w, 20.0),
                f,
                ink,
                Align::Left,
            );
            let name = "Some long name of an app";
            g.text(name, rect(10.0, 40.0, 50.0, 20.0), f, ink, Align::Left);
            if hidden {
                g.rrect(rect(0.0, 0.0, 400.0, 300.0), 0.0, Some(ink), None);
            }
            g.text(
                "Chatter",
                rect(beside, 10.0, 90.0, 20.0),
                f,
                ink,
                Align::Left,
            );
            let texts = g.texts();
            g.end();
            misfits(&texts)
                .iter()
                .map(|m| (m.kind, m.english.clone()))
                .collect::<Vec<_>>()
        })
    };
    let own = |kind, text: &str| (kind, text.to_string());
    let name = own("cut", "Some long name of an app");
    assert_eq!(kinds(Lang::English, 70.0, 100.0, false), [name]);
    assert_eq!(kinds(Lang::Long, 100.0, 150.0, false), []);
    assert_eq!(
        kinds(Lang::Long, 70.0, 100.0, false),
        [own("cut", "Page Down")]
    );
    let over = own("over", "Page Down | Chatter");
    assert_eq!(kinds(Lang::Long, 100.0, 80.0, false), [over]);
    assert_eq!(kinds(Lang::Long, 70.0, 60.0, true), []);
}
