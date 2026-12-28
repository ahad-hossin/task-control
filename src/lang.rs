//! The texts for the user in the language of the user.
//!
//! The English text stays in the code and is the key: `lang/de.txt` and `lang/es.txt` hold what
//! the others say for it. A text that is missing there is shown in English. Which macro when:
//! - `t!("Not running")` for a fixed text; `t!("Open", "verb")` when the same English has another
//!   meaning elsewhere.
//! - `tf!("{name} crashed {times}", name = .., times = ..)` with values. Whole sentences: other
//!   languages have another order. Numbers are made to text by `ui::fmt` first.
//! - `tn!(n, "{n} process", "{n} processes")` with a number that decides about the form.
//! - `n!("Space")` marks a text in a table; `lang::get` looks it up when it is shown.
//!
//! What is stored, and what an AI is told, stays English: see `english` and `stored`.

use std::borrow::Cow;
use std::cell::Cell;
use std::fmt::{Display, Write as _};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::OnceLock;

use windows::core::{Result, PWSTR};
use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

use crate::reg::{self, Root};
use crate::single::user_sid;
use crate::uninstall::run::Desk;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    English,
    German,
    Spanish,
    /// English and 40% more, to see what does not fit.
    #[cfg(test)]
    Long,
}

/// The setting: `en`, `de` or `es`. Anything else is the language of Windows.
pub const SETTING: &str = "language";

/// As `Lang`.
static CHOSEN: AtomicU8 = AtomicU8::new(0);

thread_local! {
    /// What this thread speaks instead.
    static ONLY: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// A text for the user: `&'static str`.
macro_rules! t {
    ($en:literal) => {
        $crate::lang::get($en)
    };
    ($en:literal, $meaning:literal) => {
        $crate::lang::meant($en, concat!("(", $meaning, "): ", $en))
    };
}

/// A text with values: `String`. Each `{name}` is one of the names, without a format behind it.
macro_rules! tf {
    ($en:literal, $($name:ident = $value:expr),+ $(,)?) => {
        match ($(&$value,)+) {
            ($($name,)+) => match $crate::lang::other($en, $en) {
                None => format!($en, $($name = $name),+),
                Some(to) => $crate::lang::said(
                    $en,
                    to,
                    &[$((stringify!($name), &$name as &dyn std::fmt::Display)),+],
                ),
            },
        }
    };
}

/// A text for one and a text for any other number: `String`. `tn!(n = list.len(), ..)` for a number
/// without a name, and more values follow as in `tf!`. The texts may leave out what they do not need.
#[allow(unused_macros)] // goes when the first file uses it
macro_rules! tn {
    (@ $en:literal, $($name:ident)+) => {
        match $crate::lang::other($en, $en) {
            None => format!($en),
            Some(to) => $crate::lang::said(
                $en,
                to,
                &[$((stringify!($name), &$name as &dyn std::fmt::Display)),+],
            ),
        }
    };
    ($n:ident, $($rest:tt)+) => {
        tn!($n = $n, $($rest)+)
    };
    ($n:ident = $number:expr, $one:literal, $many:literal $(, $name:ident = $value:expr)* $(,)?) => {
        match ($number, $(&$value,)*) {
            ($n, $($name,)*) => match $crate::lang::is_one($n as u64) {
                true => tn!(@ $one, $n $($name)*),
                false => tn!(@ $many, $n $($name)*),
            },
        }
    };
}

/// Marks a text where none can be looked up, as in a `const`. It stays English until `lang::get`.
macro_rules! n {
    ($en:literal) => {
        $en
    };
}

// Behind the macros, which they use.
#[cfg(test)]
mod scan;
mod stored;
#[cfg(test)]
pub(crate) mod tests;

/// The language of this thread.
pub fn now() -> Lang {
    // The language of the PC a test runs on is not to change it.
    #[cfg(test)]
    return ONLY.get().unwrap_or_else(tests::from_outside);
    #[cfg(not(test))]
    match chosen() {
        Lang::English => Lang::English,
        other => ONLY.get().unwrap_or(other),
    }
}

/// The language of the program.
pub fn chosen() -> Lang {
    match CHOSEN.load(Relaxed) {
        1 => Lang::German,
        2 => Lang::Spanish,
        _ => Lang::English,
    }
}

/// Takes the setting, or the language of Windows for anything that is none.
pub fn choose(setting: &str) {
    let lang = of(setting).unwrap_or_else(|| first(&of_windows()));
    CHOSEN.store(lang as u8, Relaxed);
}

/// Runs `job` in English: for what is stored or told to an AI.
pub fn english<T>(job: impl FnOnce() -> T) -> T {
    within(Lang::English, job)
}

pub(crate) fn within<T>(lang: Lang, job: impl FnOnce() -> T) -> T {
    struct Back(Option<Lang>);
    impl Drop for Back {
        fn drop(&mut self) {
            ONLY.set(self.0);
        }
    }
    let _back = Back(ONLY.replace(Some(lang)));
    job()
}

/// A text marked with `n!`, as it is shown.
pub fn get(en: &'static str) -> &'static str {
    meant(en, en)
}

/// The same with the key of a text that has more than one meaning: see `t!`.
pub fn meant(en: &'static str, key: &'static str) -> &'static str {
    let Some(to) = other(en, key) else { return en };
    #[cfg(test)]
    tests::note(to, en);
    to
}

/// What another language says. `None`: the English is to be shown.
pub fn other(en: &'static str, key: &'static str) -> Option<&'static str> {
    match now() {
        Lang::English => None,
        #[cfg(test)]
        Lang::Long => Some(tests::long(en)),
        lang => {
            // A key other than the text has the meaning in it, which only the file may see.
            debug_assert!(key.ends_with(en));
            let index = index(lang);
            let at = index.binary_search_by_key(&key, |e| e.0).ok()?;
            Some(index[at].1)
        }
    }
}

/// `to` with its values. `en` is the same in English.
pub fn said(en: &str, to: &str, values: &[(&str, &dyn Display)]) -> String {
    let text = fill(to, values);
    #[cfg(test)]
    tests::note(&text, &fill(en, values));
    let _ = en;
    text
}

/// Whether `n` takes the form for one.
pub fn is_one(n: u64) -> bool {
    match now() {
        Lang::English | Lang::German | Lang::Spanish => n == 1,
        #[cfg(test)]
        Lang::Long => n == 1,
    }
}

/// Numbers are written as 1.234,5 and not as 1,234.5.
pub fn decimal_comma() -> bool {
    matches!(now(), Lang::German | Lang::Spanish)
}

/// A line that was stored in English, as it is shown. What no pattern knows stays as it is: it may be
/// a name.
pub fn stored(line: &str) -> Cow<'_, str> {
    if now() == Lang::English {
        return line.into();
    }
    for en in stored::LINES {
        let Some(values) = matched(en, line) else {
            continue;
        };
        let Some(to) = other(en, en) else { break };
        let values: Vec<_> = values
            .iter()
            .map(|(n, v)| (*n, v as &dyn Display))
            .collect();
        return said(en, to, &values).into();
    }
    line.into()
}

/// The text before each `{name}`, the name, and the text after the last one.
fn holes(text: &str) -> (Vec<(&str, &str)>, &str) {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((before, (name, after))) = rest
        .split_once('{')
        .and_then(|(before, from)| Some((before, from.split_once('}')?)))
    {
        out.push((before, name));
        rest = after;
    }
    (out, rest)
}

fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let (holes, end) = holes(text);
    let mut out = String::with_capacity(text.len() + 16 * values.len());
    for (before, name) in holes {
        out += before;
        if let Some((_, value)) = values.iter().find(|v| v.0 == name) {
            let _ = write!(out, "{value}");
        }
    }
    out + end
}

/// The values with which `pattern` gives `text`. None of them is empty.
fn matched<'p, 't>(pattern: &'p str, text: &'t str) -> Option<Vec<(&'p str, &'t str)>> {
    let (holes, end) = holes(pattern);
    let Some((first, _)) = holes.first() else {
        return (pattern == text).then(Vec::new);
    };
    let mut rest = text.strip_prefix(first)?;
    let mut out = Vec::new();
    for (i, (_, name)) in holes.iter().enumerate() {
        let (value, after) = match holes.get(i + 1) {
            Some((next, _)) => rest.split_once(next)?,
            None => (rest.strip_suffix(end)?, ""),
        };
        if value.is_empty() {
            return None;
        }
        out.push((*name, value));
        rest = after;
    }
    Some(out)
}

/// Each key with its text, by key.
type Index = Vec<(&'static str, &'static str)>;

fn index(lang: Lang) -> &'static Index {
    static GERMAN: OnceLock<Index> = OnceLock::new();
    static SPANISH: OnceLock<Index> = OnceLock::new();
    match lang {
        Lang::Spanish => SPANISH.get_or_init(|| read(include_str!("../lang/es.txt"))),
        _ => GERMAN.get_or_init(|| read(include_str!("../lang/de.txt"))),
    }
}

/// Reads blocks of two lines, `en: Space` and `de: Leertaste`. `en(verb): Open` is the text with that
/// meaning, and its key starts with the bracket. Everything else is for people.
fn read(file: &'static str) -> Index {
    let mut index = Index::new();
    let mut key = None;
    for line in file.lines() {
        if let Some(en) = line.strip_prefix("en") {
            key = Some(en.strip_prefix(": ").unwrap_or(en));
        } else if let (Some(en), Some((_, to))) = (key.take(), line.split_once(": ")) {
            if !to.is_empty() {
                index.push((plain(en), plain(to)));
            }
        }
    }
    index.sort_unstable();
    index
}

/// `\n` is a new line and `\\` a backslash. Few texts have them, and those are kept for good.
fn plain(text: &'static str) -> &'static str {
    if !text.contains('\\') {
        return text;
    }
    let mut parts = text.split(r"\\").map(|part| part.replace(r"\n", "\n"));
    let first = parts.next().unwrap_or_default();
    parts.fold(first, |all, part| all + "\\" + &part).leak()
}

/// The language with the code or name `s`, as `de`, `de-AT` or `en-US`.
fn of(s: &str) -> Option<Lang> {
    match s.split('-').next()?.to_ascii_lowercase().as_str() {
        "en" => Some(Lang::English),
        "de" => Some(Lang::German),
        "es" => Some(Lang::Spanish),
        _ => None,
    }
}

/// The first one that we have too.
fn first(wanted: &[String]) -> Lang {
    let ours = wanted.iter().find_map(|name| of(name));
    ours.unwrap_or(Lang::English)
}

/// The languages in which the user of this desktop wants Windows, best first. We may run with the
/// rights of another account, for which Windows would answer otherwise.
fn of_windows() -> Vec<String> {
    let desk = Desk::read().map(|desk| desk.sid);
    if let Ok(sid) = desk.as_deref() {
        if user_sid().is_ok_and(|own| own != sid) {
            for (key, name) in [
                (r"Control Panel\Desktop", "PreferredUILanguages"),
                // Without a choice of the user, those of the PC as the user last saw them.
                (
                    r"Control Panel\Desktop\MuiCached",
                    "MachinePreferredUILanguages",
                ),
            ] {
                let list = reg::texts(Root::Users, &format!(r"{sid}\{key}"), name);
                let list = list.unwrap_or_default();
                if list.iter().any(|l| !l.is_empty()) {
                    return list;
                }
            }
        }
    }
    of_own_user().unwrap_or_default()
}

fn of_own_user() -> Result<Vec<String>> {
    let (mut count, mut len) = (0, 0);
    // SAFETY: the first call only asks for the length; the second gets a buffer of that length.
    let list = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len)?;
        let mut list = vec![0u16; len as usize];
        let to = Some(PWSTR(list.as_mut_ptr()));
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, to, &mut len)?;
        list
    };
    let names = list.split(|&u| u == 0).filter(|name| !name.is_empty());
    Ok(names.map(String::from_utf16_lossy).collect())
}
