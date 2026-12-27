//! A small JSON writer for the answers, and the masking of user names. T4.
//!
//! The writer keeps what other programs wrote apart from what is ours: a text that is not fixed
//! in the source can only be put into a `Pc`, which cleans and masks it and ends up under `pc`.

use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::OnceLock;

use crate::apps::clean;
use crate::reg::{self, Root};

/// Most bytes of the rows of one answer, which leaves room for the rest of it in 60 KB.
const ROWS: usize = 58_000;

const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
/// Profile folders that say nothing about a person.
const SHARED_NAMES: [&str; 4] = ["public", "default", "default user", "all users"];

/// One object being written.
#[derive(Default)]
pub struct Obj(String);

impl Obj {
    pub fn new() -> Obj {
        Obj::default()
    }

    fn raw(&mut self, key: &str, value: &str) -> &mut Obj {
        if !self.0.is_empty() {
            self.0.push(',');
        }
        quote(&mut self.0, key);
        self.0.push(':');
        self.0.push_str(value);
        self
    }

    pub fn num(&mut self, key: &str, v: impl Into<i128>) -> &mut Obj {
        let v: i128 = v.into();
        self.raw(key, &v.to_string())
    }

    /// A number of hundredths.
    pub fn hundredths(&mut self, key: &str, v: u64) -> &mut Obj {
        self.raw(key, &format!("{}.{:02}", v / 100, v % 100))
    }

    pub fn bool(&mut self, key: &str, v: bool) -> &mut Obj {
        self.raw(key, if v { "true" } else { "false" })
    }

    /// A text of our own. Only a fixed one is taken, so no name from the PC gets here.
    pub fn str(&mut self, key: &str, v: &'static str) -> &mut Obj {
        let mut s = String::new();
        quote(&mut s, v);
        self.raw(key, &s)
    }

    /// An ID of ours, such as `app-42`.
    pub fn id(&mut self, key: &str, kind: &'static str, n: impl Into<i128>) -> &mut Obj {
        let v: i128 = n.into();
        self.raw(key, &format!("\"{kind}-{v}\""))
    }

    /// An ID of ours made of the 12 hex digits of a hash.
    pub fn hashed(&mut self, key: &str, kind: &'static str, n: u64) -> &mut Obj {
        self.raw(key, &format!("\"{kind}-{n:012x}\""))
    }

    pub fn hex(&mut self, key: &str, bytes: &[u8]) -> &mut Obj {
        let mut s = String::from("\"");
        for b in bytes {
            let _ = write!(s, "{b:02x}");
        }
        s.push('"');
        self.raw(key, &s)
    }

    pub fn ip(&mut self, key: &str, v: IpAddr) -> &mut Obj {
        self.raw(key, &format!("\"{v}\""))
    }

    pub fn obj(&mut self, key: &str, v: Obj) -> &mut Obj {
        let v = v.done();
        self.raw(key, &v)
    }

    pub fn list(&mut self, key: &str, v: &[String]) -> &mut Obj {
        self.raw(key, &format!("[{}]", v.join(",")))
    }

    /// Everything another program could have written. Left out when there is nothing.
    pub fn pc(&mut self, pc: Pc) -> &mut Obj {
        if !pc.0 .0.is_empty() {
            self.obj("pc", pc.0);
        }
        self
    }

    pub fn done(self) -> String {
        format!("{{{}}}", self.0)
    }
}

/// The object under `pc`.
#[derive(Default)]
pub struct Pc(Obj);

impl Pc {
    pub fn new() -> Pc {
        Pc::default()
    }

    /// Cleaned, masked and cut to `max` characters. An empty one is left out.
    pub fn text(&mut self, key: &str, v: &str, max: usize) -> &mut Pc {
        let v = shown(v, max);
        if !v.is_empty() {
            let mut s = String::new();
            quote(&mut s, &v);
            self.0.raw(key, &s);
        }
        self
    }

    /// Lines, at most `max` characters together.
    pub fn lines<'a>(
        &mut self,
        key: &str,
        v: impl IntoIterator<Item = &'a str>,
        mut max: usize,
    ) -> &mut Pc {
        let mut out = Vec::new();
        for line in v {
            let line = shown(line, max);
            if line.is_empty() {
                continue;
            }
            max = max.saturating_sub(line.chars().count());
            let mut s = String::new();
            quote(&mut s, &line);
            out.push(s);
        }
        if !out.is_empty() {
            self.0.list(key, &out);
        }
        self
    }
}

/// A text from the PC as it may go out. Cut after masking, so no half of a name stays.
pub fn shown(v: &str, max: usize) -> String {
    let masked = mask(&clean(v, usize::MAX));
    masked.chars().take(max).collect()
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A list of rows that ends at 60 KB and says where to go on.
pub struct Page {
    rows: Vec<String>,
    bytes: usize,
    limit: usize,
    last: u64,
    next: Option<u64>,
}

impl Page {
    pub fn new(limit: usize) -> Page {
        Page {
            rows: Vec::new(),
            bytes: 0,
            limit,
            last: 0,
            next: None,
        }
    }

    /// False: the page is full, and `next` is the cursor of the last row in it.
    pub fn push(&mut self, cursor: u64, row: Obj) -> bool {
        let row = row.done();
        // The first row always goes in: every text in a row is cut, so none is near the limit.
        let full = self.rows.len() >= self.limit
            || (!self.rows.is_empty() && self.bytes + row.len() >= ROWS);
        if full {
            self.next = Some(self.last);
            return false;
        }
        self.bytes += row.len() + 1;
        self.rows.push(row);
        self.last = cursor;
        true
    }

    pub fn finish(self, mut head: Obj) -> String {
        head.list("rows", &self.rows);
        if let Some(next) = self.next {
            head.num("next", next);
        }
        head.done()
    }
}

/// Replaces profile folders and user names in a text.
pub fn mask(s: &str) -> String {
    static MASKER: OnceLock<Masker> = OnceLock::new();
    MASKER.get_or_init(Masker::of_this_pc).mask(s)
}

/// Lower case, one character for one, and one slash for both.
fn low(s: &str) -> Vec<char> {
    s.chars().map(low_char).collect()
}

fn low_char(c: char) -> char {
    match c {
        '/' => '\\',
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

struct Masker {
    /// Profile folders as they may be written, and whether it is our own. Longest first.
    folders: Vec<(Vec<char>, bool)>,
    /// User names and the last parts of the profile folders. Longest first.
    names: Vec<(Vec<char>, bool)>,
}

impl Masker {
    /// `folders`: every profile folder in each of its forms. `users`: our own account name.
    fn new(folders: &[(String, bool)], user: &str) -> Masker {
        let mut names = vec![(low(user), true)];
        for (folder, own) in folders {
            let last = folder.rsplit(['\\', '/']).next().unwrap_or_default();
            names.push((low(last), *own));
        }
        let shared = |n: &[char]| SHARED_NAMES.iter().any(|s| n.iter().copied().eq(s.chars()));
        names.retain(|(n, _)| n.len() > 1 && !shared(n));
        let mut folders: Vec<_> = folders
            .iter()
            .map(|(f, own)| (low(f.trim_end_matches(['\\', '/'])), *own))
            .filter(|(f, _)| f.len() > 3 && !shared(f.rsplit(|&c| c == '\\').next().unwrap_or(f)))
            .collect();
        folders.sort_by_key(|f| std::cmp::Reverse(f.0.len()));
        names.sort_by_key(|n| std::cmp::Reverse(n.0.len()));
        Masker { folders, names }
    }

    fn of_this_pc() -> Masker {
        let own = std::env::var("USERPROFILE").unwrap_or_default();
        let user = std::env::var("USERNAME").unwrap_or_default();
        let mut folders = vec![(own.clone(), true)];
        for sid in reg::subkeys(Root::Machine, PROFILES).unwrap_or_default() {
            // Accounts of people, not those of services.
            if !sid.starts_with("S-1-5-21-") && !sid.starts_with("S-1-12-1-") {
                continue;
            }
            let key = format!(r"{PROFILES}\{sid}");
            if let Ok(Some(path)) = reg::text(Root::Machine, &key, "ProfileImagePath") {
                let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
                let path = path.replace("%SystemDrive%", &drive);
                let mine = low(&path) == low(&own);
                folders.push((path, mine));
            }
        }
        let short: Vec<_> = folders
            .iter()
            .filter_map(|(f, own)| Some((short_path(f)?, *own)))
            .collect();
        folders.extend(short);
        Masker::new(&folders, &user)
    }

    fn mask(&self, s: &str) -> String {
        let text: Vec<char> = s.chars().collect();
        let lower = low(s);
        let mut out = String::new();
        let mut i = 0;
        // Whether `name` lies at `at` and ends there.
        let at = |at: usize, name: &[char]| {
            lower.get(at..).is_some_and(|l| l.starts_with(name))
                && !lower
                    .get(at + name.len())
                    .is_some_and(|c| c.is_alphanumeric())
        };
        let replaced = |own| if own { "(user)" } else { "(other user)" };
        while let Some(&c) = text.get(i) {
            let before = i.checked_sub(1).and_then(|b| lower.get(b)).copied();
            // A known profile folder, as a whole.
            let folder = self.folders.iter().find(|(f, _)| {
                at(i, f)
                    && lower
                        .get(i + f.len())
                        .is_none_or(|c| "\\\"' ,;:)<>|".contains(*c))
            });
            if let Some((f, own)) = folder {
                out += if *own {
                    "%USERPROFILE%"
                } else {
                    r"C:\Users\(other user)"
                };
                i += f.len();
                continue;
            }
            // Any folder below a `Users`, whatever leads there.
            let users = ['u', 's', 'e', 'r', 's', '\\'];
            if before == Some('\\') && lower.get(i..).is_some_and(|l| l.starts_with(&users)) {
                let mut start = i + 6;
                while lower.get(start) == Some(&'\\') {
                    start += 1;
                }
                let known = self.names.iter().find(|(n, _)| at(start, n));
                let end = known.map_or_else(
                    || {
                        let rest = lower.get(start..).unwrap_or_default();
                        let n = rest.iter().position(|c| "\\\"<>|?*:".contains(*c));
                        start + n.unwrap_or(rest.len())
                    },
                    |(n, _)| start + n.len(),
                );
                let name = lower.get(start..end).unwrap_or_default();
                let public = SHARED_NAMES
                    .iter()
                    .any(|s| name.iter().copied().eq(s.chars()));
                if !name.is_empty() && !public {
                    let own = known.is_some_and(|k| k.1);
                    let drive = out.len().checked_sub(3).and_then(|at| out.get(at..));
                    let drive = drive.is_some_and(|d| {
                        let b = d.as_bytes();
                        b[0].is_ascii_alphabetic() && b[1] == b':'
                    });
                    if own && drive {
                        out.truncate(out.len() - 3);
                        out += "%USERPROFILE%";
                    } else {
                        out.extend(text.get(i..start).unwrap_or_default());
                        out += replaced(own);
                    }
                    i = end;
                    continue;
                }
            }
            // The name by itself, as a word.
            if !before.is_some_and(char::is_alphanumeric) {
                if let Some((n, own)) = self.names.iter().find(|(n, _)| at(i, n)) {
                    out += replaced(*own);
                    i += n.len();
                    continue;
                }
            }
            out.push(c);
            i += 1;
        }
        out
    }
}

/// The 8.3 form, if the folder is there and has one.
fn short_path(path: &str) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let mut buf = [0u16; 1024];
    // SAFETY: the buffer length is passed with it, and the text ends with NUL.
    let n = unsafe { GetShortPathNameW(&HSTRING::from(path), Some(&mut buf)) } as usize;
    let short = String::from_utf16_lossy(buf.get(..n)?);
    (!short.is_empty() && low(&short) != low(path)).then_some(short)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masker() -> Masker {
        let folders = [
            (r"C:\Users\Ann Example", true),
            (r"C:\Users\ANNEXA~1", true),
            (r"C:\Users\bob", false),
            (r"D:\Homes\carol", false),
            (r"C:\Users\Public", false),
        ];
        Masker::new(&folders.map(|(f, own)| (f.to_string(), own)), "annex")
    }

    #[test]
    fn no_name_stays() {
        let m = masker();
        for (from, to) in [
            (r"C:\Users\Ann Example\a.exe", r"%USERPROFILE%\a.exe"),
            (r"c:\users\ANN EXAMPLE", "%USERPROFILE%"),
            (r"C:\Users\ANNEXA~1\x", r"%USERPROFILE%\x"),
            ("C:/Users/Ann Example/x", "%USERPROFILE%/x"),
            (
                r#"run "C:\Users\bob\b.exe" -x"#,
                r#"run "C:\Users\(other user)\b.exe" -x"#,
            ),
            (r"at D:\Homes\Carol\c", r"at C:\Users\(other user)\c"),
            (
                r"\\?\C:\Users\Someone Else\f",
                r"\\?\C:\Users\(other user)\f",
            ),
            (r"\Device\X\Users\bob\f", r"\Device\X\Users\(other user)\f"),
            (r"E:\Users\JOHNSM~1\f", r"E:\Users\(other user)\f"),
            (r"C:\\Users\\bob\\f", r"C:\\Users\\(other user)\\f"),
            (r"Task-annex by PC\Bob", r"Task-(user) by PC\(other user)"),
            (r"C--Users-carol-x", r"C--Users-(other user)-x"),
            (r"C:\Users\Public\p", r"C:\Users\Public\p"),
            ("bobsled annexed", "bobsled annexed"),
            ("üé漢", "üé漢"),
        ] {
            assert_eq!(m.mask(from), to, "{from}");
        }
    }

    #[test]
    fn this_pc() {
        let profile = std::env::var("USERPROFILE").unwrap();
        let text = format!("see {}\\a.exe", profile.to_uppercase());
        assert_eq!(mask(&text), r"see %USERPROFILE%\a.exe");
        if let Some(short) = short_path(&profile) {
            assert_eq!(mask(&short), "%USERPROFILE%");
        }
    }

    #[test]
    fn a_page_ends_at_its_size() {
        let mut page = Page::new(1000);
        let mut n = 0;
        loop {
            let mut pc = Pc::new();
            pc.text("name", &"\\".repeat(500), 500);
            let mut row = Obj::new();
            row.pc(pc);
            if !page.push(n + 1, row) {
                break;
            }
            n += 1;
        }
        let out = page.finish(Obj::new());
        assert!(out.len() <= 60 * 1024, "{}", out.len());
        assert!(out.ends_with(&format!("\"next\":{n}}}")));
    }
}
