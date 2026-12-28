//! Programs and folders in texts that other programs wrote. Without quotes nobody can tell where a
//! path with spaces ends, so all that it can mean counts.

use std::fs;
use std::path::{Path, PathBuf};

use super::guard::{is_gone, is_plain};

const PROGRAMS: [&str; 4] = [".exe", ".com", ".cmd", ".bat"];
const FILES: [&str; 8] = [
    ".exe", ".dll", ".msi", ".cmd", ".bat", ".com", ".ico", ".cpl",
];
/// More places than this where a program can end are no command that anybody means.
const MOST: usize = 64;

fn is_end(c: char) -> bool {
    c.is_whitespace() || c == '"' || c == ','
}

/// Where a file can end: behind one of these endings, unless the name goes on, as in
/// `C:\monday.com\a.exe` and `Foo.Company`.
fn ends(text: &str, endings: &[&str]) -> Vec<usize> {
    // The letters keep their length, so the places fit both texts.
    let small = text.to_ascii_lowercase();
    let found = endings
        .iter()
        .flat_map(|e| small.match_indices(e).map(|(at, e)| at + e.len()));
    let mut all: Vec<usize> = found
        .filter(|&at| text[at..].chars().next().is_none_or(is_end))
        .collect();
    all.sort_unstable();
    all
}

/// Every folder that a text of an entry can name: a file's and, because a folder can be called
/// `monday.com`, also that itself. Rather too many: they are only protected.
pub(super) fn folders(text: &str) -> Vec<PathBuf> {
    let text = text.replace('/', r"\");
    let mut all = Vec::new();
    for (at, _) in text.match_indices(r":\") {
        let Some(start) = at.checked_sub(1) else {
            continue;
        };
        if !text.as_bytes()[start].is_ascii_alphabetic() {
            continue;
        }
        let path = text[start..].split('"').next().unwrap_or_default();
        for end in ends(path, &FILES) {
            let file = Path::new(&path[..end]);
            all.extend(file.parent().map(Path::to_path_buf));
            all.push(file.into());
        }
        all.push(path.trim_end_matches(['\\', ' ', '.']).into());
    }
    all
}

/// The programs that a command can mean, by its text alone. Empty: it cannot be told.
pub(super) fn programs(command: &str) -> Vec<PathBuf> {
    let command = command.trim().replace('/', r"\");
    let found: Vec<&str> = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map(|q| q.0).into_iter().collect(),
        None => ends(&command, &PROGRAMS)
            .into_iter()
            .map(|end| &command[..end])
            .collect(),
    };
    let paths = found.into_iter().map(PathBuf::from);
    paths
        .filter(|p| is_plain(p) && p.parent().is_some())
        .collect()
}

/// Whether everything that Windows could start for this command is surely not there, or `fine`.
/// Windows tries every place where the name can end, and adds `.exe`.
pub(super) fn all_gone_or(command: &str, fine: &dyn Fn(&Path) -> bool) -> bool {
    if programs(command).is_empty() {
        return false;
    }
    let command = command.trim().replace('/', r"\");
    let starts: Vec<&str> = match command.strip_prefix('"') {
        Some(quoted) => vec![quoted.split('"').next().unwrap_or_default()],
        None => {
            let ends = command.char_indices().filter(|(_, c)| is_end(*c));
            let ends = ends.map(|(at, _)| at).chain([command.len()]);
            ends.take(MOST + 1).map(|end| &command[..end]).collect()
        }
    };
    starts.len() <= MOST
        && starts
            .iter()
            .flat_map(|s| [PathBuf::from(s), format!("{s}.exe").into()])
            .all(|p| is_absent(&p) || fine(&p))
}

/// No program is there. A folder is none.
fn is_absent(path: &Path) -> bool {
    if fs::metadata(path).is_ok_and(|m| m.is_dir()) || is_gone(path) {
        return true;
    }
    // Not found, no such folder, no name for a file, no path at all.
    const NEVER: [i32; 4] = [2, 3, 123, 161];
    let error = fs::symlink_metadata(path).err();
    !is_plain(path)
        && error
            .and_then(|e| e.raw_os_error())
            .is_some_and(|e| NEVER.contains(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uninstall::remove::tests::Dir;

    fn paths(all: &[&str]) -> Vec<PathBuf> {
        all.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn folders_of_entries() {
        for (text, want) in [
            (r"C:\Foo\", &[r"C:\Foo"][..]),
            (
                r#""C:\Program Files\Foo Bar\unins000.exe" /SILENT"#,
                &[r"C:\Program Files\Foo Bar"],
            ),
            (
                r"C:\Program Files\Foo Bar\unins000.exe /x",
                &[r"C:\Program Files\Foo Bar"],
            ),
            (r"c:\foo\APP.EXE,0", &[r"c:\foo"]),
            (r#"rundll32 "D:\a\b.dll",Run "E:\c""#, &[r"D:\a", r"E:\c"]),
            // An ending in the name of a folder is none.
            (
                r"C:\Program Files\monday.com",
                &[r"C:\Program Files\monday.com"],
            ),
            (
                r#""C:\Program Files\monday.com\u.exe" /S"#,
                &[r"C:\Program Files\monday.com"],
            ),
            (r"C:\PF\Foo.Company\run.exe -k", &[r"C:\PF\Foo.Company"]),
            (r"C:/PF/Foo/u.exe /S", &[r"C:\PF\Foo"]),
            (r"C:\PF\a.com b\c.exe", &[r"C:\PF\a.com b"]),
        ] {
            let got = folders(text);
            for want in paths(want) {
                assert!(got.contains(&want), "{text}: {got:?}");
            }
        }
        for text in ["MsiExec.exe /X{1}", "", r":\", r"ü:\x"] {
            assert!(folders(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn programs_of_commands() {
        for (text, want) in [
            (r#""C:\Foo\a b.exe" /x"#, &[r"C:\Foo\a b.exe"][..]),
            (r"C:\Foo\a b.EXE /x y.exe", &[r"C:\Foo\a b.EXE"]),
            (r"C:/Foo/a.exe /S", &[r"C:\Foo\a.exe"]),
            (
                r"C:\Program Files\Foo.Company\svc.exe -k",
                &[r"C:\Program Files\Foo.Company\svc.exe"],
            ),
            (
                r"C:\PF\Foo.com b\c.exe -k",
                &[r"C:\PF\Foo.com", r"C:\PF\Foo.com b\c.exe"],
            ),
            (r"C:\PF\a  b\c.exe", &[r"C:\PF\a  b\c.exe"]),
            (r"foo.exe", &[]),
            (r#""C:\Foo\a.exe"#, &[]),
            (r"\\pc\a.exe", &[]),
            (r"C:\Foo\..\a.exe", &[]),
        ] {
            assert_eq!(programs(text), paths(want), "{text}");
        }
    }

    #[test]
    fn gone_only_if_nothing_can_be_meant() {
        let dir = Dir::new("command");
        let at = |s: &str| format!(r"{}\{s}", dir.0.display());
        let gone = |c: &str| all_gone_or(c, &|_| false);
        dir.file(r"Foo.Company\svc.exe");
        dir.file(r"Foo.com b\c.exe");
        dir.file(r"two  gaps\d.exe");
        dir.file("bare.exe");
        for there in [
            r"Foo.Company\svc.exe -k",
            r"Foo.com b\c.exe -k",
            r"two  gaps\d.exe",
            "bare /x a.exe",
            r"Foo.Company\svc",
        ] {
            let there = at(there);
            assert!(!gone(&there), "{there}");
            assert!(!gone(&there.replace('\\', "/")), "{there}");
        }
        assert!(!gone(&format!("\"{}\" /x", at(r"Foo.Company\svc"))));
        for away in [
            r"Foo.Company\not.exe -k",
            r"Foo.com b\not.exe",
            r"none\x.exe /a /b",
        ] {
            let away = at(away);
            assert!(gone(&away), "{away}");
            assert!(gone(&away.replace('\\', "/")), "{away}");
            assert!(gone(&format!("\"{}\" /x", at(r"none\x.exe"))));
        }
        assert!(all_gone_or(&at(r"Foo.Company\svc.exe -k"), &|p| p.ends_with("svc.exe")));
        assert!(!gone(&(at("none.exe") + &" x".repeat(100))));
    }
}
