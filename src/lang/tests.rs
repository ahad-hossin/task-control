use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use super::scan::{is_text, read as scanned, sources, Source};
use super::*;

/// The language of a whole test run, for pictures: `en`, `de`, `es` or `long`.
pub const OUTSIDE: &str = "TASKCONTROL_LANG";

pub(super) fn from_outside() -> Lang {
    static LANG: OnceLock<Lang> = OnceLock::new();
    *LANG.get_or_init(|| match std::env::var(OUTSIDE).as_deref() {
        Ok("long") => Lang::Long,
        Ok(other) => of(other).unwrap_or_else(|| panic!("{OUTSIDE}={other}")),
        Err(_) => Lang::English,
    })
}

// ----- What was shown, for the test of the layout -----

thread_local! {
    /// Each text that came from here in another language, with its English.
    static SHOWN: RefCell<HashMap<String, String>> = RefCell::default();
    /// What `longer` has said.
    static LONGER: RefCell<HashMap<String, String>> = RefCell::default();
}

pub(super) fn note(shown: &str, en: &str) {
    SHOWN.with_borrow_mut(|all| {
        if !all.contains_key(shown) {
            all.insert(shown.into(), en.into());
        }
    });
}

/// `shown` in English, if any part of it is a text of ours and not only data.
pub fn in_english(shown: &str) -> Option<String> {
    SHOWN.with_borrow(|all| {
        if let Some(en) = all.get(shown) {
            return Some(en.clone());
        }
        let mut found: Vec<_> = all
            .iter()
            .filter(|(part, _)| whole_words(shown, part).is_some())
            .collect();
        found.sort_by_key(|(part, _)| std::cmp::Reverse(part.len()));
        let mut out = shown.to_string();
        for (part, en) in &found {
            if let Some(at) = whole_words(&out, part) {
                out.replace_range(at..at + part.len(), en);
            }
        }
        (!found.is_empty()).then_some(out)
    })
}

/// Where `part` is in `all`, and not inside of a word.
fn whole_words(all: &str, part: &str) -> Option<usize> {
    let end = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    let mut found = all.match_indices(part).map(|(at, _)| at);
    found.find(|&at| {
        !part.is_empty()
            && end(all[..at].chars().next_back())
            && end(all[at + part.len()..].chars().next())
    })
}

/// A text of ours in the language `Long`: with 40% more of itself behind it.
pub(super) fn long(en: &'static str) -> &'static str {
    thread_local! {
        static DONE: RefCell<HashMap<&'static str, &'static str>> = RefCell::default();
    }
    DONE.with_borrow_mut(|done| *done.entry(en).or_insert_with(|| stretched(en, en).leak()))
}

/// `text` with 40% more letters, taken from what is fixed in `pattern`.
fn stretched(pattern: &str, text: &str) -> String {
    let (holes, end) = holes(pattern);
    let fixed: String = holes.iter().map(|h| h.0).chain([end]).collect();
    let more = (fixed.chars().count() * 2).div_ceil(5);
    let more: String = fixed.trim_start().chars().take(more).collect();
    format!("{text}{more}")
}

/// `s` as `Gfx` is to draw it. In the language `Long`, a text that is not marked yet is found in the
/// source and stretched here; one that is marked is long already, and data stays as it is.
///
/// shortcut: it goes by the words, so an app that is called like one of our texts is taken for ours.
/// It can go once every file in `open` is marked.
pub fn longer(s: &str) -> Cow<'_, str> {
    if now() != Lang::Long {
        return s.into();
    }
    if let Some(done) = LONGER.with_borrow(|all| all.get(s).cloned()) {
        return done.into();
    }
    let long = match in_english(s) {
        Some(_) => s.to_string(),
        None => unmarked(s).unwrap_or_else(|| s.into()),
    };
    if long != s {
        note(&long, s);
        LONGER.with_borrow_mut(|all| all.insert(long.clone(), long.clone()));
    }
    LONGER.with_borrow_mut(|all| all.insert(s.into(), long.clone()));
    long.into()
}

fn unmarked(s: &str) -> Option<String> {
    /// Texts without a value, and patterns with one.
    static LOOSE: OnceLock<(HashSet<String>, Vec<String>)> = OnceLock::new();
    let (texts, patterns) = LOOSE.get_or_init(|| {
        let all = sources().into_iter().flat_map(|s| s.loose).map(|l| l.1);
        let (patterns, texts): (HashSet<_>, HashSet<_>) = all.partition(|t| t.contains('{'));
        // `{} of {}` fits many a name.
        let letters = |p: &str| {
            let (holes, end) = holes(p);
            let fixed = holes.iter().map(|h| h.0).chain([end]);
            fixed
                .flat_map(str::chars)
                .filter(|c| c.is_alphabetic())
                .count()
        };
        let patterns = patterns.into_iter().filter(|p| letters(p) > 3);
        // More fixed text says more surely what it is.
        let mut patterns: Vec<_> = patterns.collect();
        patterns.sort_by_key(|p| (std::cmp::Reverse(p.len()), p.clone()));
        (texts, patterns)
    });
    if texts.contains(s) {
        return Some(stretched(s, s));
    }
    if let Some(pattern) = patterns.iter().find(|p| matched(p, s).is_some()) {
        return Some(stretched(pattern, s));
    }
    // Put together from more than one.
    for between in ["\n", " \u{b7} ", ", "] {
        if s.contains(between) {
            let parts: Vec<_> = s.split(between).map(|p| (p, unmarked(p))).collect();
            return parts.iter().any(|p| p.1.is_some()).then(|| {
                let parts = parts.into_iter().map(|(p, long)| long.unwrap_or(p.into()));
                parts.collect::<Vec<_>>().join(between)
            });
        }
    }
    None
}

// ----- The files -----

const FILES: [(&str, Lang); 2] = [("de", Lang::German), ("es", Lang::Spanish)];

/// Every text has to be there. Until all are translated a missing one is only counted.
const COMPLETE: bool = false;

/// About as long as most values are: a name, a number with its unit.
const VALUE: usize = 20;

struct Block {
    /// Comments before it.
    notes: Vec<String>,
    key: String,
    to: String,
}

fn file(code: &str) -> PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    root.join("lang").join(format!("{code}.txt"))
}

fn escaped(text: &str) -> String {
    text.replace('\\', r"\\").replace('\n', r"\n")
}

/// The lines before the first block, and the blocks. `Err` for a line that is out of place.
fn blocks(code: &str, text: &str) -> std::result::Result<(Vec<String>, Vec<Block>), String> {
    let (mut head, mut notes, mut out) = (Vec::new(), Vec::new(), Vec::<Block>::new());
    let mut key = None;
    let mut begun = false;
    for (n, line) in (1..).zip(text.lines()) {
        let wrong = || format!("{code}.txt:{n}: {line}");
        let line = line.trim_end();
        if let Some(en) = key.take() {
            let to = line.strip_prefix(code).and_then(|l| l.strip_prefix(':'));
            out.push(Block {
                notes: std::mem::take(&mut notes),
                key: en,
                to: plain(to.ok_or_else(wrong)?.trim_start().to_string().leak()).into(),
            });
        } else if line.starts_with('[') {
            begun = true;
        } else if line.starts_with('#') && !begun {
            head.push(line.into());
        } else if line.starts_with('#') {
            notes.push(line.into());
        } else if let Some(en) = line.strip_prefix("en") {
            let en = en.strip_prefix(": ").unwrap_or(en);
            key = Some(plain(en.to_string().leak()).to_string());
        } else if !line.is_empty() {
            return Err(wrong());
        }
    }
    Ok((head, out))
}

fn names(text: &str) -> Vec<&str> {
    let mut names: Vec<_> = holes(text).0.iter().map(|h| h.1).collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// What is wrong with the marked texts themselves.
fn wrong_keys(all: &[Source]) -> Vec<String> {
    let mut wrong = Vec::new();
    for source in all {
        for key in &source.keys {
            let mut say = |what: &str| {
                wrong.push(format!(
                    "{}:{}: {what}: {:?}",
                    source.path, key.line, key.text
                ));
            };
            if key.text.trim() != key.text || key.text.is_empty() {
                say("begins or ends with a space: make it a whole sentence");
            }
            let used = names(&key.text);
            let is_name = |n: &&str| n.chars().all(|c| c.is_ascii_lowercase() || c == '_');
            if !used.iter().all(is_name) || used.contains(&"") {
                say("only {name} may stand in brackets; make numbers to text before");
            }
            match &key.names {
                Some(names) if used.iter().any(|u| !names.iter().any(|n| n == u)) => {
                    say("a name without a value");
                }
                _ => {}
            }
            if key.max.is_some_and(|max| length(&key.text) > max) {
                say("too long for its place");
            }
        }
    }
    wrong
}

/// In UTF-16, with room for the values.
fn length(text: &str) -> usize {
    let (holes, end) = holes(text);
    let fixed = holes.iter().map(|h| h.0).chain([end]);
    fixed.map(|f| f.encode_utf16().count()).sum::<usize>() + holes.len() * VALUE
}

/// What is wrong in the file of a language, and what is missing there.
fn check(code: &str, text: &str, all: &[Source]) -> (Vec<String>, Vec<String>) {
    let blocks = match blocks(code, text) {
        Ok((_, blocks)) => blocks,
        Err(line) => return (vec![line], Vec::new()),
    };
    let keys: BTreeMap<_, _> = all
        .iter()
        .flat_map(|s| s.keys.iter().map(|k| (k.key.as_str(), (k, &s.path))))
        .collect();
    let (mut wrong, mut there) = (Vec::new(), HashSet::new());
    for b in &blocks {
        let mut say = |what: &str| wrong.push(format!("{code}.txt: {what}: {:?}", b.key));
        if !there.insert(b.key.as_str()) {
            say("twice");
        }
        let Some((key, _)) = keys.get(b.key.as_str()) else {
            say("no text in the program");
            continue;
        };
        if b.to.is_empty() {
            there.remove(b.key.as_str());
            continue;
        }
        if names(&b.to) != names(&key.text) {
            say("not the same names in brackets");
        }
        let everywhere = all.iter().flat_map(|s| &s.keys).filter(|k| k.key == b.key);
        let max = everywhere.filter_map(|k| k.max).min();
        if max.is_some_and(|max| length(&b.to) > max) {
            say("too long for its place");
        }
    }
    let missing = keys.iter().filter(|(k, _)| !there.contains(*k));
    let missing = missing.map(|(k, (_, path))| format!("{path}: {k:?}"));
    (wrong, missing.collect())
}

#[test]
fn the_files_have_what_the_program_says() {
    let all = sources();
    let mut wrong = wrong_keys(&all);
    for (code, _) in FILES {
        let text = std::fs::read_to_string(file(code)).unwrap();
        let (bad, missing) = check(code, &text, &all);
        wrong.extend(bad);
        println!("{code}.txt: {} texts are missing", missing.len());
        if COMPLETE {
            wrong.extend(missing);
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Run it after texts were marked or changed: `lang::tests::add_missing_blocks`.
#[test]
#[ignore = "writes lang/*.txt"]
fn add_missing_blocks() {
    let all = sources();
    for (code, _) in FILES {
        let old = std::fs::read_to_string(file(code)).unwrap();
        let text = completed(code, &old, &all);
        std::fs::write(file(code), text).unwrap();
    }
}

/// The file with a block for every text, in the order of the source. A block for a text that is gone
/// goes to the end, where `the_files_have_what_the_program_says` complains until somebody looks.
fn completed(code: &str, old: &str, all: &[Source]) -> String {
    let (head, blocks) = blocks(code, old).unwrap();
    let mut old: BTreeMap<_, _> = blocks.into_iter().map(|b| (b.key.clone(), b)).collect();
    let mut out = head.join("\n") + "\n";
    let mut done = HashSet::new();
    let mut add = |out: &mut String, key: &str, old: Option<Block>| {
        if done.insert(key.to_string()) {
            let (notes, to) = old.map_or_else(Default::default, |b| (b.notes, b.to));
            for note in notes {
                *out += &format!("\n{note}");
            }
            let colon = if key.starts_with('(') && key.contains("): ") {
                ""
            } else {
                ": "
            };
            *out += &format!("\nen{colon}{}\n{code}: {}", escaped(key), escaped(&to));
            out.truncate(out.trim_end().len());
            out.push('\n');
        }
    };
    for source in all.iter().filter(|s| !s.keys.is_empty()) {
        out += &format!("\n[{}]\n", source.path);
        for key in &source.keys {
            let block = old.remove(&key.key);
            add(&mut out, &key.key, block);
        }
    }
    if !old.is_empty() {
        out += "\n[no longer in the program]\n";
        for (key, block) in old {
            add(&mut out, &key, Some(block));
        }
    }
    out
}

// ----- What was forgotten -----

/// The files that are not marked yet, from the lists in `open`: one for each who marks.
fn open() -> Vec<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/lang/open");
    let mut out = Vec::new();
    // Git keeps no empty folder: without one, nothing is open.
    for list in std::fs::read_dir(dir).into_iter().flatten() {
        let list = std::fs::read_to_string(list.unwrap().path()).unwrap();
        out.extend(list.lines().filter(|l| !l.is_empty()).map(String::from));
    }
    out
}

#[test]
fn no_text_is_forgotten() {
    let (all, open) = (sources(), open());
    let mut wrong = String::new();
    for path in &open {
        if !all.iter().any(|s| s.path == *path) {
            wrong += &format!("{path}: in src/lang/open, but there is no such file\n");
        }
    }
    for source in all.iter().filter(|s| !open.contains(&s.path)) {
        for (line, text) in &source.loose {
            wrong += &format!("{}:{line}: {text:?}\n", source.path);
        }
    }
    assert!(
        wrong.is_empty(),
        "\n{wrong}Mark these, or say `// lang: no` behind what no user reads."
    );
}

/// For those who mark: `lang::tests::what_is_open` with `--nocapture`, and `TASKCONTROL_FILES` for
/// only the files with that in their path.
#[test]
#[ignore = "prints a list"]
fn what_is_open() {
    let only = std::env::var("TASKCONTROL_FILES").unwrap_or_default();
    for source in sources().iter().filter(|s| s.path.contains(&only)) {
        for (line, text) in &source.loose {
            println!("{}:{line}: {text:?}", source.path);
        }
    }
}

// ----- The rest -----

#[test]
fn english_is_the_text_itself() {
    let text: &'static str = "Page Up";
    assert!(std::ptr::eq(get(text), text));
    assert_eq!(t!("Open", "verb"), "Open");
    assert_eq!(tf!("{b} and {a}", a = 1, b = "two"), "two and 1");
    assert_eq!(stored("File: C:\\a.exe"), "File: C:\\a.exe");
    assert!(!decimal_comma());
}

#[test]
fn others_come_from_their_file() {
    let all = || (t!("Page Up"), tf!("Num {digit}", digit = 7));
    assert_eq!(all(), ("Page Up", "Num 7".into()));
    let german = within(Lang::German, all);
    assert_eq!(german, ("Bild auf", "Num 7".into()));
    let spanish = within(Lang::Spanish, all);
    assert_eq!(spanish, ("Re Pág", "Núm 7".into()));
    // One that is in no file.
    let none = || {
        let text = t!("Nobody says this");
        (text, tf!("Nobody says {what}", what = "this"))
    };
    assert_eq!(within(Lang::German, none), (none().0, none().1));
}

#[test]
fn a_thread_goes_back_to_its_language() {
    let shown = || get("Space");
    within(Lang::German, || {
        assert_eq!(shown(), "Leertaste");
        assert_eq!(english(shown), "Space");
        let broken = std::panic::catch_unwind(|| english(|| panic!("as it should")));
        assert!(broken.is_err());
        assert_eq!(shown(), "Leertaste");
        // Another thread has its own.
        assert_eq!(std::thread::spawn(shown).join().unwrap(), "Space");
    });
    assert_eq!(shown(), "Space");
}

#[test]
fn values_go_where_the_language_wants_them() {
    let values: [(&str, &dyn Display); 2] = [("name", &"{times}"), ("times", &3)];
    let text = fill("{times} mal ist {name} abgest\u{fc}rzt", &values);
    assert_eq!(text, "3 mal ist {times} abgest\u{fc}rzt");
    assert_eq!(fill("nothing", &values), "nothing");
}

#[test]
fn one_and_many() {
    let say = |n: u32| {
        tn!(
            n,
            "{n} process of {app}",
            "{n} processes of {app}",
            app = "x"
        )
    };
    assert_eq!(
        [0, 1, 2].map(say).join("|"),
        "0 processes of x|1 process of x|2 processes of x"
    );
    // A form may leave out the number, and the number may be shown as text.
    let list = [1, 2, 3];
    let say = |list: &[i32]| {
        let many = crate::ui::fmt::count(list.len() as u64 * 1000);
        tn!(n = list.len(), "One flag", "{many} flags", many = many)
    };
    assert_eq!(
        (say(&list[..1]), say(&list)),
        ("One flag".into(), "3,000 flags".into())
    );
    for lang in [Lang::English, Lang::German, Lang::Spanish] {
        within(lang, || {
            assert_eq!([0, 1, 2, 21].map(is_one), [false, true, false, false])
        });
    }
}

#[test]
fn stored_lines_are_read() {
    let german = |line| within(Lang::German, || stored(line).into_owned());
    assert_eq!(german("File: C:\\To: a.exe"), "Datei: C:\\To: a.exe");
    assert_eq!(german("From: D:\\Old"), "Von: D:\\Old");
    // Not one of the patterns, and one without a value.
    assert_eq!(german("Nobody: 1"), "Nobody: 1");
    assert_eq!(german("File: "), "File: ");
    assert_eq!(german("Notepad"), "Notepad");
}

#[test]
fn patterns_give_their_values_back() {
    assert_eq!(
        matched("When {a} is {b}", "When it is on"),
        Some(vec![("a", "it"), ("b", "on")])
    );
    assert_eq!(matched("{a} is {b}.", "it is on"), None);
    assert_eq!(matched("{a} is on", " is on"), None);
    assert_eq!(matched("Changed", "Changed"), Some(vec![]));
    assert_eq!(matched("Changed", "Changed it"), None);
}

#[test]
fn the_language_of_windows() {
    let first = |all: &[&str]| first(&all.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(first(&["de-AT", "en-US"]), Lang::German);
    assert_eq!(first(&["fr-FR", "es-MX", "de-DE"]), Lang::Spanish);
    // Windows itself is in English then.
    assert_eq!(first(&["en-GB", "de-DE"]), Lang::English);
    assert_eq!(first(&["fr-FR", ""]), Lang::English);
    assert_eq!(first(&[]), Lang::English);
    assert_eq!(
        (of("de"), of("windows"), of("")),
        (Some(Lang::German), None, None)
    );
    let real = of_own_user().unwrap();
    assert!(
        !real.is_empty() && real.iter().all(|l| l.contains('-')),
        "{real:?}"
    );
    assert!(!of_windows().is_empty());
}

#[test]
fn mistakes_in_a_file_are_found() {
    let source = r#"
        fn a() { t!("Open", "verb"); tf!("{n} of {all}", n = 1, all = 2); t!("Gone") }
        // lang: max 8
        fn b() { t!("Short") }

        fn c() { Err("Not marked"); h!("Not for the user"); x("Quiet"); // lang: no
            let y = f("icon_name", "SELECT a FROM b"); }
        #[cfg(test)]
        mod tests { fn d() { x("In a test") } }
    "#;
    let source = scanned("a.rs", source);
    let keys: Vec<_> = source.keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(keys, ["(verb): Open", "{n} of {all}", "Gone", "Short"]);
    // The comment stands behind all of its line.
    assert_eq!(source.loose, []);
    let all = [source];
    assert_eq!(wrong_keys(&all), Vec::<String>::new());
    let file = "# Head\n\n[a.rs]\n# note\nen(verb): Open\nde: \u{d6}ffnen\n\nen: {n} of {all}\nde: {n} von {al}\n\
                en: Short\nde: Viel zu lang\nen: Short\nde: Kurz\nen: Old\nde: Alt\nen: Gone\nde:\n";
    let (wrong, missing) = check("de", file, &all);
    assert_eq!(
        wrong,
        [
            "de.txt: not the same names in brackets: \"{n} of {all}\"",
            "de.txt: too long for its place: \"Short\"",
            "de.txt: twice: \"Short\"",
            "de.txt: no text in the program: \"Old\"",
        ]
    );
    assert_eq!(missing, ["a.rs: \"Gone\""]);
    let new = completed("de", file, &all);
    assert!(
        new.starts_with("# Head\n\n[a.rs]\n\n# note\nen(verb): Open\nde: \u{d6}ffnen\n"),
        "{new}"
    );
    assert!(new.contains("\nen: Gone\nde:\n"), "{new}");
    assert!(
        new.ends_with("[no longer in the program]\n\nen: Old\nde: Alt\n"),
        "{new}"
    );
    assert_eq!(completed("de", &new, &all), new);
}

#[test]
fn mistakes_in_a_mark_are_found() {
    let source = r#"fn a() { t!("Half "); tf!("{n:.1} W", n = 1); tf!("{a} {b}", a = x == y); }"#;
    let wrong = wrong_keys(&[scanned("a.rs", source)]);
    assert_eq!(wrong.len(), 4, "{wrong:#?}");
}

#[test]
fn what_looks_like_a_text() {
    for s in [
        "Settings",
        "Exit\u{2026}",
        "not now",
        "{} apps",
        "The drive C:\\ is full",
        " more",
        "On, ",
    ] {
        assert!(is_text(s), "{s}");
    }
    for s in [
        "CPU",
        "FriendlyName",
        "a.exe",
        "play",
        "{} {}",
        "GB",
        "SOFTWARE\\Microsoft\\Windows NT\\A",
        "DELETE FROM event",
        "\u{b7}",
        "",
    ] {
        assert!(!is_text(s), "{s}");
    }
}

#[test]
fn the_long_language() {
    within(Lang::Long, || {
        assert_eq!(t!("Settings"), "SettingsSett");
        assert_eq!(tf!("{name} is on", name = "Chatter"), "Chatter is onis ");
        assert_eq!(
            in_english("Chatter is onis ").as_deref(),
            Some("Chatter is on")
        );
        assert_eq!(
            in_english("SettingsSett: x").as_deref(),
            Some("Settings: x")
        );
        assert_eq!(in_english("Chatter"), None);
        // Long already, and data.
        assert_eq!(longer("SettingsSett"), "SettingsSett");
        assert_eq!(longer("Chatter"), "Chatter");
    });
    assert_eq!(longer("Settings"), "Settings");
}
