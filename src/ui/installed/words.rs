//! What the page says about apps and what they left. Nothing here draws or asks Windows.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::apps::windows_dir;
use crate::ui::fmt;
use crate::uninstall::{App, Class, Find, Hive, How, Outcome, What};

const DAY: i64 = 86_400;

/// A column of the list, and what it is sorted by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Sort {
    Name,
    Installed,
    Used,
    Size,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Name, Sort::Installed, Sort::Used, Sort::Size];

    pub fn name(self) -> &'static str {
        match self {
            Sort::Name => "Name",
            Sort::Installed => "Installed",
            Sort::Used => "Last used",
            Sort::Size => "Size",
        }
    }

    /// The order in words, as the first click gives it or the other way round.
    pub fn order(self, back: bool) -> &'static str {
        match (self, back) {
            (Sort::Name, false) => "A to Z",
            (Sort::Name, true) => "Z to A",
            (Sort::Installed, false) => "newest first",
            (Sort::Installed, true) => "oldest first",
            (Sort::Used, false) => "longest ago first",
            (Sort::Used, true) => "latest first",
            (Sort::Size, false) => "largest first",
            (Sort::Size, true) => "smallest first",
        }
    }

    /// True when the arrow in the head points down.
    pub fn down(self, back: bool) -> bool {
        matches!(self, Sort::Installed | Sort::Size) != back
    }
}

/// Whether anything can be said about when it was used. Without its folder nothing can.
fn watched(a: &App) -> bool {
    a.last_used.is_some() || a.folder.is_some()
}

/// What is not known stands at the end, either way.
pub(super) fn compare(a: &App, b: &App, sort: Sort, back: bool) -> Ordering {
    // Known first; then by the value, for "not seen" as if it was never used.
    let values = |a: &App| match sort {
        Sort::Name => Some(0),
        Sort::Installed => a.date.map(|d| -d),
        Sort::Used => watched(a).then(|| a.last_used.unwrap_or(0)),
        Sort::Size => a.size.map(|s| -i64::try_from(s).unwrap_or(i64::MAX)),
    };
    let (x, y) = (values(a), values(b));
    let known = x.is_none().cmp(&y.is_none());
    let name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
    let turn = |o: Ordering| if back { o.reverse() } else { o };
    match sort {
        Sort::Name => turn(name),
        _ => known.then(turn(x.cmp(&y))).then(name),
    }
    .then_with(|| a.id.cmp(&b.id))
}

/// `3 days ago`, by the calendar.
pub(super) fn ago(t: i64, now: i64) -> String {
    let day = |t| fmt::day_start(t).unwrap_or(t);
    // A day has 23 or 25 hours when the clocks change.
    let days = (day(now) - day(t) + DAY / 2).div_euclid(DAY).max(0);
    let of = |n: i64, unit: &str| match n {
        1 => format!("1 {unit} ago"),
        n => format!("{n} {unit}s ago"),
    };
    match days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=30 => of(days, "day"),
        31..=364 => of(days / 30, "month"),
        _ => of(days / 365, "year"),
    }
}

/// `Dec 3`, and `Dec 2024` where the day does not matter any more.
fn date(t: i64, now: i64) -> String {
    let day = fmt::axis_time(t, 60 * DAY);
    if now - t < 300 * DAY {
        return day;
    }
    let year = fmt::axis_time(t, 1000 * DAY);
    let part = |s: &str, end: char| s.split(end).next().unwrap_or_default().to_string();
    format!("{} {}", part(&day, ' '), part(&year, '-'))
}

/// A cell of the list. What is not known is a dash.
pub(super) fn cell(a: &App, column: Sort, now: i64) -> String {
    match column {
        Sort::Name => a.name.clone(),
        Sort::Installed => a.date.map_or("\u{2013}".into(), |t| date(t, now)),
        Sort::Used => match a.last_used {
            Some(t) => ago(t, now),
            None if watched(a) => "Not seen".into(),
            None => "\u{2013}".into(),
        },
        Sort::Size => a.size.map_or("\u{2013}".into(), fmt::bytes),
    }
}

/// The same in a sentence of its own, for the open row and the screen reader.
pub(super) fn fact(a: &App, column: Sort, now: i64) -> String {
    match column {
        Sort::Used if a.last_used.is_none() && watched(a) => {
            "Not seen running since Task Control watches".into()
        }
        _ => match cell(a, column, now) {
            c if c == "\u{2013}" => "Not known".into(),
            c => c,
        },
    }
}

/// `1 thing`, `14 things`.
pub(super) fn count(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    }
}

/// Several finds together.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Sum {
    /// Files and folders.
    pub files: usize,
    /// Keys, values and services.
    pub entries: usize,
    pub bytes: u64,
    /// The size of a file or folder is not known.
    pub more: bool,
}

impl Sum {
    pub fn of<'a>(finds: impl Iterator<Item = &'a Find>) -> Sum {
        let mut s = Sum::default();
        for f in finds {
            match f.what {
                What::Folder(_) | What::File(_) => {
                    s.files += 1;
                    s.bytes = s.bytes.saturating_add(f.size.unwrap_or(0));
                    s.more |= f.size.is_none();
                }
                _ => s.entries += 1,
            }
        }
        s
    }

    pub fn n(&self) -> usize {
        self.files + self.entries
    }

    /// Empty where there is nothing with a size.
    pub fn size(&self) -> String {
        match (self.files, self.more, self.bytes) {
            (0, ..) => String::new(),
            (_, true, 0) => "size not known".into(),
            (_, true, b) => format!("more than {}", fmt::bytes(b)),
            (_, false, b) => fmt::bytes(b),
        }
    }

    /// `14 things, 312 MB`.
    pub fn words(&self) -> String {
        let n = count(self.n(), "thing", "things");
        match self.size() {
            s if s.is_empty() => n,
            s => format!("{n}, {s}"),
        }
    }
}

/// Whether `what` is the uninstall entry of `app`.
fn own_entry(app: &App, what: &What) -> bool {
    let What::Key(hive, key) = what else {
        return false;
    };
    let sid = match hive {
        Hive::User(sid) => sid,
        Hive::Machine => "",
    };
    app.entry(sid)
        .is_some_and(|(h, k)| h == *hive && k.eq_ignore_ascii_case(key))
}

/// True when the app was not uninstalled, but is taken away without its uninstaller.
pub(super) fn forced(app: &App, finds: &[Find]) -> bool {
    app.how == How::Missing || finds.iter().any(|f| own_entry(app, &f.what))
}

/// A thing that was found, in words.
pub(super) struct Named {
    pub icon: &'static str,
    pub name: String,
    /// What and where it is, without what is the same for everything of this user.
    pub place: String,
    /// All of its path.
    pub full: String,
    /// What Explorer can show.
    pub path: Option<PathBuf>,
}

fn short(folder: &Path) -> String {
    let all = folder.display().to_string();
    let lower = all.to_ascii_lowercase(); // as long as `all`
    if lower.contains(r"\windows\start menu") {
        return "Start menu".into();
    }
    let users = format!(r"{}\users\", windows_dir()[..2].to_ascii_lowercase());
    match lower.strip_prefix(&users).and_then(|rest| rest.find('\\')) {
        Some(at) => all[users.len() + at + 1..].to_string(),
        None => all,
    }
}

pub(super) fn describe(app: &App, what: &What) -> Named {
    let path = |p: &Path, icon| {
        let name = p.file_name().unwrap_or(p.as_os_str());
        let name = name.to_string_lossy().into_owned();
        let folder = p.parent().map(short).unwrap_or_default();
        Named {
            icon,
            place: format!(r"{}\{name}", folder.trim_end_matches('\\')),
            name,
            full: p.display().to_string(),
            path: Some(p.into()),
        }
    };
    let root = |h: &Hive| match h {
        Hive::Machine => "HKEY_LOCAL_MACHINE",
        Hive::User(_) => "HKEY_CURRENT_USER",
    };
    let entry = |icon, name: &str, place: String, full: String| Named {
        icon,
        name: name.into(),
        place,
        full,
        path: None,
    };
    match what {
        What::Folder(p) => path(p, "folder"),
        What::File(p) => path(p, "file"),
        What::Key(h, k) => {
            let last = k.rsplit('\\').next().unwrap_or(k);
            // The key of its own entry is often only a number.
            let name = if own_entry(app, what) {
                &app.name
            } else {
                last
            };
            entry(
                "blocks",
                name,
                format!("Registry, {k}"),
                format!(r"{}\{k}", root(h)),
            )
        }
        What::Value(h, k, v) => {
            let v = if v.is_empty() { "(Default)" } else { v };
            let full = format!("{}\\{k}\nValue {v}", root(h));
            entry("blocks", v, format!("Registry, {k}, {v}"), full)
        }
        What::Service(id) => {
            let text = format!("Service {id}");
            entry("server_square", id, text.clone(), text)
        }
    }
}

/// The question before anything is removed: title and text.
pub(super) fn question(app: &App, finds: &[Find]) -> (String, String) {
    let ticked = || finds.iter().filter(|f| f.ticked);
    let sum = Sum::of(ticked());
    let mut text = Vec::new();
    let unsure = ticked().filter(|f| f.class == Class::Probably);
    let unsure: Vec<String> = unsure.map(|f| describe(app, &f.what).name).collect();
    if !unsure.is_empty() {
        let more = unsure.len().saturating_sub(3);
        let mut names = unsure[..unsure.len().min(3)].join(", ");
        if more > 0 {
            names = format!("{names} and {more} more");
        }
        let n = match unsure.len() {
            1 => "One".to_string(),
            n => n.to_string(),
        };
        text.push(format!("{n} of them may belong to another app: {names}."));
    }
    if sum.files > 0 {
        let what = count(sum.files, "file or folder goes", "files and folders go");
        text.push(format!("{what} to the Recycle Bin ({}).", sum.size()));
    }
    if sum.entries > 0 {
        let what = count(
            sum.entries,
            "registry entry is saved first and then removed. You can put it back.",
            "registry entries are saved first and then removed. You can put them back.",
        );
        text.push(what);
    }
    let title = format!(
        "Remove {} of {}?",
        count(sum.n(), "thing", "things"),
        app.name
    );
    (title, text.join("\n\n"))
}

/// What was done, and how it comes back.
pub(super) fn outcome(o: &Outcome) -> (String, String) {
    let n = (o.files + o.entries) as usize;
    if n == 0 {
        return ("Nothing was removed".into(), String::new());
    }
    let mut title = format!("Removed {}", count(n, "thing", "things"));
    if o.bytes > 0 {
        title = format!("{title}, {}", fmt::bytes(o.bytes));
    }
    let mut text = Vec::new();
    if o.files > 0 {
        text.push("Files are in the Recycle Bin. To bring one back, choose Restore there.");
    }
    if o.backup.is_some() {
        text.push(
            "The registry entries were saved. You can put them back here, or later under \
             \"Removed earlier\" above the list.",
        );
    }
    (title, text.join(" "))
}
