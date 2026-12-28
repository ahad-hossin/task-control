//! Registry keys as they are. A link is seen as one and never followed: with our rights somebody
//! else's link would lead anywhere. So every step of a path is opened by itself, from the key
//! above it, and what was opened stays open until the work on it is done.

use std::fmt::Write;

use windows::core::{Error, Owned, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_KEY_DELETED, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
    NTSTATUS,
};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ,
    KEY_SET_VALUE, KEY_WOW64_64KEY, REG_CREATED_NEW_KEY, REG_LINK, REG_OPTION_OPEN_LINK,
    REG_SAM_FLAGS, REG_VALUE_TYPE,
};

use super::{Hive, What};
use crate::lang;
use crate::single::wide;

/// More than this is not backed up, and so not removed.
const MOST: usize = 50 << 20;
const LINK: &str = n!("It has a link to another place in it");
const ODD: &str = n!("It has a name that cannot be saved");
const DELETE: REG_SAM_FLAGS = REG_SAM_FLAGS(0x1_0000);
/// These are reached as Windows gives them; the last of them is a link by design.
const MACHINE: [&str; 2] = ["SOFTWARE", r"SYSTEM\CurrentControlSet\Services"];

windows::core::link!("ntdll.dll" "system" fn NtDeleteKey(key: HKEY) -> NTSTATUS);

type Key = Owned<HKEY>;
type Done<T = ()> = Result<T, String>;

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Node {
    /// With the names above it, below the root of the hive.
    pub path: String,
    /// Name, type and content.
    pub values: Vec<(String, u32, Vec<u8>)>,
    pub keys: Vec<Node>,
}

fn plain(e: Error) -> String {
    e.message().trim_end().to_string()
}

/// `path` without its beginning `start`, whatever the case.
pub(super) fn below<'a>(path: &'a str, start: &str) -> Option<&'a str> {
    let (first, rest) = path.split_at_checked(start.len())?;
    let rest = match rest.strip_prefix('\\') {
        Some(rest) => rest,
        None => rest.is_empty().then_some("")?,
    };
    first.eq_ignore_ascii_case(start).then_some(rest)
}

/// Opens the key itself, also if it is a link.
fn step(above: HKEY, name: &str, rights: REG_SAM_FLAGS, link: bool) -> Done<Option<Key>> {
    let name = wide(name);
    let mut h = HKEY::default();
    let how = if link { REG_OPTION_OPEN_LINK.0 } else { 0 };
    // SAFETY: `name` ends with NUL, and the handle is closed once.
    unsafe {
        let name = PCWSTR(name.as_ptr());
        match RegOpenKeyExW(above, name, Some(how), rights | KEY_WOW64_64KEY, &mut h) {
            ERROR_SUCCESS => Ok(Some(Owned::new(h))),
            ERROR_FILE_NOT_FOUND | ERROR_KEY_DELETED => Ok(None),
            e => Err(plain(e.into())),
        }
    }
}

/// True also if Windows does not say.
fn is_link(key: HKEY) -> bool {
    let name = wide("SymbolicLinkValue");
    let mut kind = Default::default();
    // SAFETY: `name` ends with NUL; only the type is asked for.
    let e = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            None,
        )
    };
    match e {
        ERROR_FILE_NOT_FOUND => false,
        ERROR_SUCCESS => kind == REG_LINK,
        _ => true,
    }
}

/// Opens a key with no link on the way to it. The names have to be plain: see `is_plain`.
fn open(hive: &Hive, path: &str, rights: REG_SAM_FLAGS) -> Done<Option<Key>> {
    let (root, first, rest) = match hive {
        Hive::Machine => MACHINE
            .iter()
            .find_map(|m| Some((HKEY_LOCAL_MACHINE, *m, below(path, m)?)))
            .ok_or(t!("This part of the registry is not looked at"))?,
        Hive::User(sid) => (HKEY_USERS, sid.as_str(), path),
    };
    if rest.is_empty() || !is_plain(path) {
        return Err(lang::get(ODD).into());
    }
    let Some(mut key) = step(root, first, KEY_READ, false)? else {
        return Ok(None);
    };
    let mut names = rest.split('\\').peekable();
    while let Some(name) = names.next() {
        let rights = if names.peek().is_some() {
            KEY_READ
        } else {
            rights
        };
        let Some(next) = step(*key, name, rights, true)? else {
            return Ok(None);
        };
        if is_link(*next) {
            return Err(lang::get(LINK).into());
        }
        key = next;
    }
    Ok(Some(key))
}

/// Names that every function and a `.reg` file take as they are.
pub(super) fn is_plain(path: &str) -> bool {
    path.split('\\')
        .all(|name| !name.is_empty() && is_name(name))
}

fn is_name(name: &str) -> bool {
    !name.contains(|c: char| c.is_control())
}

/// The names below an open key.
fn names(key: HKEY) -> Done<Vec<String>> {
    let mut names = Vec::new();
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let name = Some(PWSTR(buf.as_mut_ptr()));
        // SAFETY: `len` is the size of `buf`.
        match unsafe {
            RegEnumKeyExW(
                key,
                names.len() as u32,
                name,
                &mut len,
                None,
                None,
                None,
                None,
            )
        } {
            ERROR_SUCCESS => {
                let name = String::from_utf16(&buf[..len as usize]).ok();
                names.push(name.filter(|n| is_name(n)).ok_or_else(|| lang::get(ODD))?);
            }
            ERROR_NO_MORE_ITEMS => return Ok(names),
            e => return Err(plain(e.into())),
        }
    }
}

fn values(key: HKEY, room: &mut usize) -> Done<Vec<(String, u32, Vec<u8>)>> {
    let mut all = Vec::new();
    let mut data = vec![0u8; 4096];
    loop {
        let mut buf = [0u16; 16_384];
        let (mut len, mut size, mut kind) = (buf.len() as u32, data.len() as u32, 0u32);
        // SAFETY: `len` and `size` are the sizes of the buffers.
        let e = unsafe {
            RegEnumValueW(
                key,
                all.len() as u32,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut size),
            )
        };
        match e {
            ERROR_SUCCESS => {
                let name = String::from_utf16(&buf[..len as usize]).ok();
                let name = name.filter(|n| is_name(n)).ok_or_else(|| lang::get(ODD))?;
                *room = room
                    .checked_sub(size as usize + name.len() + 64)
                    .ok_or_else(|| t!("It is too large to be saved first"))?;
                all.push((name, kind, data[..size as usize].to_vec()));
            }
            ERROR_MORE_DATA if size as usize <= MOST => {
                data = vec![0; (size as usize).max(data.len() * 2)];
            }
            ERROR_MORE_DATA => return Err(t!("It is too large to be saved first").into()),
            ERROR_NO_MORE_ITEMS => return Ok(all),
            e => return Err(plain(e.into())),
        }
    }
}

fn node(key: HKEY, path: &str, room: &mut usize) -> Done<Node> {
    let mut keys = Vec::new();
    let values = values(key, room)?;
    for name in names(key)? {
        *room = room
            .checked_sub(path.len() + 64)
            .ok_or_else(|| t!("It is too large to be saved first"))?;
        // One that is gone by now needs no saving.
        let Some(next) = step(key, &name, KEY_READ, true)? else {
            continue;
        };
        if is_link(*next) {
            return Err(lang::get(LINK).into());
        }
        keys.push(node(*next, &format!(r"{path}\{name}"), room)?);
    }
    Ok(Node {
        path: path.into(),
        values,
        keys,
    })
}

/// The key with everything in it. An error if it is, has or is below a link.
pub(super) fn read(hive: &Hive, path: &str) -> Done<Option<Node>> {
    let Some(key) = open(hive, path, KEY_READ)? else {
        return Ok(None);
    };
    node(*key, path, &mut MOST.clone()).map(Some)
}

/// One value of a key: its type and content.
pub(super) fn read_value(hive: &Hive, path: &str, name: &str) -> Done<Option<(u32, Vec<u8>)>> {
    let Some(key) = open(hive, path, KEY_READ)? else {
        return Ok(None);
    };
    let all = values(*key, &mut MOST.clone())?;
    let same = |n: &str| n.to_lowercase() == name.to_lowercase();
    let found = all.into_iter().find(|(n, ..)| same(n));
    Ok(found.map(|(_, kind, data)| (kind, data)))
}

/// Names of the keys in a key. Empty if it is not there.
pub(super) fn inside(hive: &Hive, path: &str) -> Done<Vec<String>> {
    match open(hive, path, KEY_READ)? {
        Some(key) => names(*key),
        None => Ok(Vec::new()),
    }
}

/// Deletes the key with everything in it. A link in it goes, and what that leads to stays. Already
/// gone is fine.
pub(super) fn delete(hive: &Hive, path: &str) -> Done {
    match open(hive, path, KEY_READ | DELETE)? {
        Some(key) => delete_open(*key),
        None => Ok(()),
    }
}

fn delete_open(key: HKEY) -> Done {
    if !is_link(key) {
        for name in names(key)? {
            if let Some(next) = step(key, &name, KEY_READ | DELETE, true)? {
                delete_open(*next)?;
            }
        }
    }
    // SAFETY: the key is open. By handle: a name could mean another key by now.
    unsafe { NtDeleteKey(key) }.ok().map_err(plain)
}

/// Already gone is fine.
pub(super) fn delete_value(hive: &Hive, path: &str, name: &str) -> Done {
    let Some(key) = open(hive, path, KEY_READ | KEY_SET_VALUE)? else {
        return Ok(());
    };
    let name = wide(name);
    // SAFETY: `name` ends with NUL.
    match unsafe { RegDeleteValueW(*key, PCWSTR(name.as_ptr())) } {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        e => Err(plain(e.into())),
    }
}

// ---- The file ----

// lang: no
const HEAD: &str = "Windows Registry Editor Version 5.00";
const NOTE: &str = "; Removed by Task Control with ";

/// What `reg.exe import` reads, with the name of the app in the first comment. `parts`: of `part`.
pub(super) fn file(app: &str, parts: &[String]) -> Done<String> {
    if parts.iter().map(String::len).sum::<usize>() > MOST * 4 {
        return Err(t!("It is too large to be saved first").into());
    }
    let app: String = app.chars().filter(|c| !c.is_control()).collect();
    Ok(format!("{HEAD}\r\n\r\n{NOTE}{app}\r\n{}", parts.concat()))
}

/// A key, value or service as it is now, for a file. Empty if it is gone.
pub(super) fn part(what: &What) -> Done<String> {
    let mut out = String::new();
    match what {
        What::Key(hive, path) => {
            if let Some(node) = read(hive, path)? {
                write_node(&mut out, hive, &node);
            }
        }
        What::Value(hive, path, name) => {
            if !is_name(name) {
                return Err(lang::get(ODD).into());
            }
            if let Some((kind, data)) = read_value(hive, path, name)? {
                write_head(&mut out, hive, path);
                write_value(&mut out, name, kind, &data);
            }
        }
        What::Service(id) => {
            let path = service_key(id)?;
            // One that is going already is not removed by us, and put back it would go again.
            let going = is_deleted(&Hive::Machine, &path)?;
            if let Some(node) = read(&Hive::Machine, &path)?.filter(|_| !going) {
                write_node(&mut out, &Hive::Machine, &node);
            }
        }
        What::Folder(_) | What::File(_) => {}
    }
    Ok(out)
}

/// The app that `file` was given.
pub(super) fn saved_app(text: &str) -> Option<&str> {
    let text = text.strip_prefix(HEAD)?.trim_start();
    text.strip_prefix(NOTE)?.lines().next()
}

pub(super) fn service_key(id: &str) -> Done<String> {
    if id.is_empty() || id.contains('\\') || !is_name(id) {
        return Err(lang::get(ODD).into());
    }
    Ok(format!(r"{}\{id}", MACHINE[1]))
}

/// Set on a service that is deleted as soon as nobody has it open any more, or with the restart.
const DELETED: &str = "DeleteFlag";
pub(super) const RESTART: &str = n!("Windows removes it with the next restart");

/// Whether the key is that of a service which only waits for its end.
pub(super) fn is_deleted(hive: &Hive, path: &str) -> Done<bool> {
    let mark = read_value(hive, path, DELETED)?;
    Ok(mark.is_some_and(|(_, data)| data.iter().any(|&b| b != 0)))
}

/// Keys and their values, in the order of the file.
type Saved = Vec<(Hive, String, Vec<(String, u32, Vec<u8>)>)>;

/// Reads what `file` wrote, and nothing else.
fn parse(text: &str) -> Done<Saved> {
    let bad = t!("The saved entries are damaged");
    let text = text.strip_prefix(HEAD).ok_or(bad)?;
    let mut all = Saved::new();
    // A long value goes on in the next line.
    for line in text.replace(",\\\r\n  ", ",").split("\r\n") {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(key) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let (hive, path) = match key.split_once('\\').ok_or(bad)? {
                ("HKEY_LOCAL_MACHINE", path) => (Hive::Machine, path),
                ("HKEY_USERS", rest) => {
                    let (sid, path) = rest.split_once('\\').ok_or(bad)?;
                    (Hive::User(sid.into()), path)
                }
                _ => return Err(bad.into()),
            };
            all.push((hive, path.into(), Vec::new()));
            continue;
        }
        let (name, value) = match line.strip_prefix('@') {
            Some(rest) => (String::new(), rest),
            None => unquote(line).ok_or(bad)?,
        };
        let value = value.strip_prefix("=hex(").and_then(|v| v.split_once("):"));
        let (kind, data) = value.ok_or(bad)?;
        let kind = u32::from_str_radix(kind, 16).map_err(|_| bad)?;
        let bytes = data.split(',').filter(|b| !b.is_empty());
        let data: Result<_, _> = bytes.map(|b| u8::from_str_radix(b, 16)).collect();
        let (.., values) = all.last_mut().ok_or(bad)?;
        values.push((name, kind, data.map_err(|_| bad)?));
    }
    Ok(all)
}

/// The name in quotes at the start, and what follows it.
fn unquote(line: &str) -> Option<(String, &str)> {
    let mut name = String::new();
    let mut chars = line.strip_prefix('"')?.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => name.push(chars.next()?.1),
            '"' => return Some((name, &line[at + 2..])),
            c => name.push(c),
        }
    }
    None
}

/// Puts back what `file` wrote. Not with `reg.exe`: that would follow a link which somebody made in
/// the meantime, with our rights, and it changes texts that have no end.
pub(super) fn restore(text: &str) -> Done {
    // All of it is understood before anything is written.
    let all = parse(text)?;
    for (hive, path, _) in &all {
        // What is written to such a one goes with it.
        if *hive == Hive::Machine && below(path, MACHINE[1]).is_some() && is_deleted(hive, path)? {
            return Err(t!("A service in it is not gone yet. Restart the PC first").into());
        }
    }
    for (hive, path, values) in all {
        let key = make(&hive, &path)?;
        for (name, kind, mut data) in values {
            let name = wide(name);
            // Windows looks behind a text that has no end, and makes it longer if it finds a zero.
            let len = data.len();
            data.extend([0xff; 2]);
            // SAFETY: `name` ends with NUL.
            unsafe {
                let name = PCWSTR(name.as_ptr());
                RegSetValueExW(*key, name, None, REG_VALUE_TYPE(kind), Some(&data[..len]))
                    .ok()
                    .map_err(plain)?;
            }
        }
    }
    Ok(())
}

/// Opens the key for writing, or makes it and what is missing above it. No link on the way.
fn make(hive: &Hive, path: &str) -> Done<Key> {
    let rights = KEY_READ | KEY_SET_VALUE;
    if let Some(key) = open(hive, path, rights)? {
        return Ok(key);
    }
    let (above, name) = path.rsplit_once('\\').ok_or_else(|| lang::get(ODD))?;
    let above = match hive {
        Hive::Machine if MACHINE.iter().any(|m| m.eq_ignore_ascii_case(above)) => {
            step(HKEY_LOCAL_MACHINE, above, KEY_READ, false)?.ok_or_else(|| lang::get(ODD))?
        }
        Hive::User(sid) if !above.contains('\\') => {
            // The first key of a hive is there, or the user is not signed in.
            open(hive, above, KEY_READ)?
                .ok_or_else(|| tf!("The user {user} is not signed in", user = sid))?
        }
        _ => make(hive, above)?,
    };
    create(*above, name, rights)
}

/// Makes a key that is not there. If a link of that name came in the meantime, it is opened itself:
/// else Windows would make what it leads to, with our rights, and call it a new key.
fn create(above: HKEY, name: &str, rights: REG_SAM_FLAGS) -> Done<Key> {
    let name = wide(name);
    let (mut key, mut how) = (HKEY::default(), Default::default());
    // SAFETY: `name` ends with NUL, and the handle is closed once.
    let key = unsafe {
        RegCreateKeyExW(
            above,
            PCWSTR(name.as_ptr()),
            None,
            None,
            REG_OPTION_OPEN_LINK,
            rights | KEY_WOW64_64KEY,
            None,
            &mut key,
            Some(&mut how),
        )
        .ok()
        .map_err(plain)?;
        Owned::new(key)
    };
    if how != REG_CREATED_NEW_KEY {
        return Err(lang::get(LINK).into());
    }
    Ok(key)
}

fn write_node(out: &mut String, hive: &Hive, node: &Node) {
    write_head(out, hive, &node.path);
    for (name, kind, data) in &node.values {
        write_value(out, name, *kind, data);
    }
    for key in &node.keys {
        write_node(out, hive, key);
    }
}

fn write_head(out: &mut String, hive: &Hive, path: &str) {
    let _ = match hive {
        Hive::Machine => write!(out, "\r\n[HKEY_LOCAL_MACHINE\\{path}]\r\n"),
        Hive::User(sid) => write!(out, "\r\n[HKEY_USERS\\{sid}\\{path}]\r\n"),
    };
}

fn write_value(out: &mut String, name: &str, kind: u32, data: &[u8]) {
    if name.is_empty() {
        out.push('@');
    } else {
        let name = name.replace('\\', r"\\").replace('"', "\\\"");
        let _ = write!(out, "\"{name}\"");
    }
    let _ = write!(out, "=hex({kind:x}):");
    for (i, byte) in data.iter().enumerate() {
        // Lines of the length that Windows' own editor writes.
        let end = match (i + 1 == data.len(), i % 25) {
            (true, _) => "",
            (_, 24) => ",\\\r\n  ",
            _ => ",",
        };
        let _ = write!(out, "{byte:02x}{end}");
    }
    out.push_str("\r\n");
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::reg::{self, Root};
    use crate::single::user_sid;
    use windows::Win32::System::Registry::{KEY_CREATE_LINK, KEY_WRITE, REG_OPTION_CREATE_LINK};

    /// A key of a test below `HKEY_CURRENT_USER`, gone at its end.
    pub(in super::super) struct Lab {
        pub hive: Hive,
        pub top: String,
    }

    const TOP: &str = r"Software\TaskControlTest";

    impl Lab {
        pub fn new(name: &str) -> Lab {
            let lab = Lab {
                hive: Hive::User(user_sid().unwrap()),
                top: format!(r"{TOP}\{name} {}", std::process::id()),
            };
            let _ = delete(&lab.hive, &lab.top); // of a run that was ended
                                                 // The end of another test can take the empty key above away in this moment.
            let made = (0..20).any(|_| reg::create(Root::User, &lab.top, false).is_ok());
            assert!(made, "no key for the test");
            lab
        }

        pub fn key(&self, name: &str) -> String {
            let key = format!(r"{}\{name}", self.top);
            reg::create(Root::User, &key, false).unwrap();
            key
        }

        /// A registry link. `to` as the kernel names keys.
        pub fn link(&self, name: &str, to: &str) -> Result<(), windows::core::Error> {
            let name = wide(format!(r"{}\{name}", self.top));
            let mut key = HKEY::default();
            let to: Vec<u8> = to.encode_utf16().flat_map(u16::to_le_bytes).collect();
            // SAFETY: the texts end with NUL and live long enough.
            unsafe {
                RegCreateKeyExW(
                    windows::Win32::System::Registry::HKEY_CURRENT_USER,
                    PCWSTR(name.as_ptr()),
                    None,
                    None,
                    REG_OPTION_CREATE_LINK,
                    KEY_CREATE_LINK | KEY_WRITE,
                    None,
                    &mut key,
                    None,
                )
                .ok()?;
                let key = Owned::new(key);
                let name = wide("SymbolicLinkValue");
                RegSetValueExW(*key, PCWSTR(name.as_ptr()), None, REG_LINK, Some(&to)).ok()
            }
        }

        pub fn kernel(&self, key: &str) -> String {
            let Hive::User(sid) = &self.hive else {
                unreachable!()
            };
            format!(r"\REGISTRY\USER\{sid}\{key}")
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = delete(&self.hive, &self.top);
            // Goes only when no other test has a key in it, which Windows checks as it deletes.
            use windows::Win32::System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER};
            let top = wide(TOP);
            // SAFETY: `top` ends with NUL.
            let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(top.as_ptr())) };
        }
    }

    fn set(key: &str, name: &str, kind: u32, data: &[u8]) {
        let (len, data) = (data.len(), [data, &[0xff; 2]].concat()); // as in `restore`
        let key = wide(key);
        let mut h = HKEY::default();
        let name = wide(name);
        // SAFETY: as in `Lab::link`.
        unsafe {
            let root = windows::Win32::System::Registry::HKEY_CURRENT_USER;
            RegOpenKeyExW(root, PCWSTR(key.as_ptr()), None, KEY_WRITE, &mut h)
                .ok()
                .unwrap();
            let h = Owned::new(h);
            let kind = REG_VALUE_TYPE(kind);
            RegSetValueExW(*h, PCWSTR(name.as_ptr()), None, kind, Some(&data[..len]))
                .ok()
                .unwrap();
        }
    }

    fn save(app: &str, all: &[What]) -> Done<String> {
        file(app, &all.iter().map(part).collect::<Done<Vec<_>>>()?)
    }

    /// Windows makes the target of a link that leads nowhere, and says that the key is new.
    #[test]
    fn no_key_is_made_through_a_link_that_leads_nowhere() {
        let lab = Lab::new("dangling");
        let target = format!(r"{}\target", lab.top);
        lab.link("link", &lab.kernel(&target)).unwrap();
        let above = open(&lab.hive, &lab.top, KEY_READ).unwrap().unwrap();
        assert!(create(*above, "link", KEY_READ | KEY_SET_VALUE).is_err());
        assert!(!reg::exists(Root::User, &target).unwrap());
        assert!(make(&lab.hive, &format!(r"{}\link", lab.top)).is_err());
        assert!(!reg::exists(Root::User, &target).unwrap());
        // A usual one is made, to stay.
        let key = create(*above, "new", KEY_READ | KEY_SET_VALUE).unwrap();
        assert!(!is_link(*key) && reg::exists(Root::User, &format!(r"{}\new", lab.top)).unwrap());
    }

    #[test]
    fn a_service_that_waits_for_its_end() {
        let lab = Lab::new("deleted");
        assert_eq!(is_deleted(&lab.hive, &lab.top), Ok(false));
        reg::set_number(Root::User, &lab.top, "DeleteFlag", 0).unwrap();
        assert_eq!(is_deleted(&lab.hive, &lab.top), Ok(false));
        reg::set_number(Root::User, &lab.top, "DeleteFlag", 1).unwrap();
        assert_eq!(is_deleted(&lab.hive, &lab.top), Ok(true));
        assert_eq!(
            is_deleted(&lab.hive, &format!(r"{}\none", lab.top)),
            Ok(false)
        );
        let dhcp = service_key("Dhcp").unwrap();
        assert_eq!(is_deleted(&Hive::Machine, &dhcp), Ok(false));
    }

    /// PF 5: what a link in a key leads to is never touched.
    #[test]
    fn a_link_is_removed_and_its_target_stays() {
        let lab = Lab::new("links");
        let target = lab.key("target");
        lab.key(r"target\deep");
        reg::set_text(Root::User, &target, "v", "stays").unwrap();
        lab.key(r"app\in");
        lab.link(r"app\in\link", &lab.kernel(&target)).unwrap();
        let app = format!(r"{}\app", lab.top);
        // The link works, so that the test means something.
        let through = reg::text(Root::User, &format!(r"{app}\in\link"), "v").unwrap();
        assert_eq!(through.as_deref(), Some("stays"));

        for (path, what) in [
            (app.clone(), "has one"),
            (format!(r"{app}\in\link"), "is one"),
            (format!(r"{app}\in\link\deep"), "below one"),
        ] {
            assert_eq!(read(&lab.hive, &path), Err(LINK.into()), "{what}");
        }
        for path in [r"in\link", r"in\link\deep"] {
            assert_eq!(
                delete(&lab.hive, &format!(r"{app}\{path}")),
                Err(LINK.into())
            );
        }
        delete(&lab.hive, &app).unwrap();
        assert!(!reg::exists(Root::User, &app).unwrap());
        assert_eq!(
            reg::text(Root::User, &target, "v").unwrap().as_deref(),
            Some("stays")
        );
        assert_eq!(reg::subkeys(Root::User, &target).unwrap(), ["deep"]);
        delete(&lab.hive, &app).unwrap();

        // Windows' own function, for the record: `reg::delete_key` is not used here either way.
        lab.key("other");
        lab.link(r"other\link", &lab.kernel(&target)).unwrap();
        let done = reg::delete_key(Root::User, &format!(r"{}\other", lab.top));
        println!(
            "RegDeleteTreeW: {done:?}, target: {:?}",
            reg::subkeys(Root::User, &target)
        );
    }

    /// PF 5: from the hive of a user nothing leads into the one of the machine.
    #[test]
    fn a_link_from_a_user_to_the_machine_does_not_work() {
        let lab = Lab::new("to the machine");
        let made = lab.link("link", r"\REGISTRY\MACHINE\SOFTWARE\Microsoft");
        let link = format!(r"{}\link", lab.top);
        let read = reg::subkeys(Root::User, &link);
        println!("made: {made:?}, read: {:?}", read.as_ref().map(Vec::len));
        assert!(read.map_or(true, |keys| keys.is_empty()));
    }

    /// Tests share the key above their labs. The end of one takes nothing from another.
    #[test]
    fn labs_side_by_side_leave_each_other_alone() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let on = || !stop.load(std::sync::atomic::Ordering::Relaxed);
        std::thread::scope(|s| {
            for i in 0..2 {
                s.spawn(move || {
                    while on() {
                        drop(Lab::new(&format!("short {i}")));
                    }
                });
            }
            let mut lost = 0;
            for _ in 0..150 {
                let made = std::panic::catch_unwind(|| {
                    let lab = Lab::new("long");
                    (0..11).for_each(|i| _ = lab.key(&format!("{i}")));
                    reg::subkeys(Root::User, &lab.top).unwrap().len()
                });
                lost += u32::from(made.ok() != Some(11));
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(lost, 0);
        });
    }

    /// PF 7: every type and odd names come back as they were.
    #[test]
    fn reg_exe_takes_what_save_wrote() {
        let lab = Lab::new("import");
        let key = lab.key("saved");
        for name in ["a]b", "[c", "d;e", " f ", "ü ☂ 文", "g\"h", "%i%", "@", "="] {
            let key = lab.key(&format!(r"saved\{name}"));
            set(&key, "n", 4, &[1, 0, 0, 0]);
        }
        let deep = lab.key(r"saved\deep\deeper");
        set(&deep, "", 1, &[b'x', 0, 0, 0]);
        lab.key(r"saved\empty");
        for kind in (0..=12).chain([0x7f, 0xffff, 0x8000_0001, u32::MAX]) {
            for data in [&[][..], &[7], &[1, 2, 3, 4], &[9; 8], &[0; 70]] {
                set(&key, &format!("{kind} {}", data.len()), kind, data);
            }
        }
        // A text without its end, one with half a character, and a list with a hole in it.
        set(&key, "no end", 1, &[b'x', 0]);
        set(&key, "half", 1, &[b'x', 0, 0]);
        set(&key, "lone", 1, &[0, 0xd8, 0, 0]);
        set(&key, "hole", 7, &[b'x', 0, 0, 0, 0, 0, b'y', 0, 0, 0, 0, 0]);
        let long: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        set(&key, "long", 3, &long);
        for name in [
            "",
            "@",
            r"back\slash\",
            "quo\"te",
            "; no comment",
            "]",
            " ",
            "=",
            "ü ☂ 文",
            "\\\"",
        ] {
            set(&key, name, 1, &[b'v', 0, 0, 0]);
        }
        set(&key, &"n".repeat(16_383), 4, &[1, 2, 3, 4]);

        let before = read(&lab.hive, &key).unwrap().unwrap();
        assert_eq!((before.values.len(), before.keys.len()), (101, 11));
        let what = [What::Key(lab.hive.clone(), key.clone())];
        let text = save("An App\r\n[HKEY_LOCAL_MACHINE\\SOFTWARE\\Foo]", &what).unwrap();
        assert_eq!(
            saved_app(&text),
            Some(r"An App[HKEY_LOCAL_MACHINE\SOFTWARE\Foo]")
        );
        delete(&lab.hive, &key).unwrap();
        assert_eq!(read(&lab.hive, &key).unwrap(), None);

        restore(&text).unwrap();
        let after = read(&lab.hive, &key).unwrap().unwrap();
        for (b, a) in before.values.iter().zip(&after.values) {
            assert_eq!((&b.0, b.1, b.2.len()), (&a.0, a.1, a.2.len()));
        }
        assert!(before == after, "content or keys differ");
        // Again, over what is there.
        restore(&text).unwrap();
        let sorted = |node: &Node| {
            let mut values = node.values.clone();
            values.sort();
            values
        };
        let again = read(&lab.hive, &key).unwrap().unwrap();
        assert!(again.keys == before.keys && sorted(&again) == sorted(&before));

        // The user can also open the file without us. Windows then ends texts that have no end.
        delete(&lab.hive, &key).unwrap();
        let dir = super::super::remove::tests::Dir::new("import");
        let file = dir.0.join("saved.reg");
        super::super::remove::write_new(&file, &text).unwrap();
        let reg = format!(r"{}\System32\reg.exe", crate::apps::windows_dir());
        let done = std::process::Command::new(reg)
            .arg("import")
            .arg(&file)
            .arg("/reg:64")
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        let taken = read(&lab.hive, &key).unwrap().unwrap();
        assert!(before.keys == taken.keys && before.values.len() == taken.values.len());
        for (b, t) in before.values.iter().zip(&taken.values) {
            let text = matches!(b.1, 1 | 2 | 7);
            let same = b.2 == t.2
                || text && t.2.starts_with(&b.2) && t.2[b.2.len()..].iter().all(|&z| z == 0);
            assert!((&b.0, b.1) == (&t.0, t.1) && same, "{:?} {:?}", b.0, b.1);
        }
    }

    /// A link that somebody made after the entries were removed.
    #[test]
    fn nothing_is_put_back_through_a_link() {
        let lab = Lab::new("back");
        let target = lab.key("target");
        let key = lab.key(r"app\deep");
        set(&key, "v", 4, &[1, 0, 0, 0]);
        let text = save(
            "x",
            &[What::Key(lab.hive.clone(), format!(r"{}\app", lab.top))],
        )
        .unwrap();
        delete(&lab.hive, &format!(r"{}\app", lab.top)).unwrap();
        lab.link("app", &lab.kernel(&target)).unwrap();
        assert_eq!(restore(&text), Err(LINK.into()));
        assert!(reg::subkeys(Root::User, &target).unwrap().is_empty());
        assert!(reg::values(Root::User, &target).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_file_changes_nothing() {
        let lab = Lab::new("damaged");
        let Hive::User(sid) = &lab.hive else {
            unreachable!()
        };
        let good = format!("{HEAD}\r\n\r\n[HKEY_USERS\\{sid}\\{}\\new]\r\n", lab.top);
        for bad in [
            "\"v\"=hex(4):0g\r\n",
            "\"v=hex(4):00\r\n",
            "\"v\"=dword:00000001\r\n",
            "[HKEY_CLASSES_ROOT\\x]\r\n",
            "text\r\n",
        ] {
            assert!(restore(&format!("{good}{bad}")).is_err(), "{bad}");
        }
        assert!(restore("").is_err());
        assert!(reg::subkeys(Root::User, &lab.top).unwrap().is_empty());
        restore(&good).unwrap();
        assert_eq!(reg::subkeys(Root::User, &lab.top).unwrap(), ["new"]);
        // Only the places that things are removed from.
        for key in [
            "HKEY_LOCAL_MACHINE\\SYSTEM\\Setup\\x",
            "HKEY_LOCAL_MACHINE\\SAM\\x",
        ] {
            assert!(restore(&format!("{HEAD}\r\n\r\n[{key}]\r\n")).is_err());
        }
    }

    #[test]
    fn single_values_and_what_is_gone() {
        let lab = Lab::new("values");
        let key = lab.key("run");
        set(&key, "Mine", 1, &[b'v', 0, 0, 0]);
        set(&key, "Other", 1, &[b'o', 0, 0, 0]);
        let value = |name: &str| What::Value(lab.hive.clone(), key.clone(), name.into());
        let text = save("x", &[value("mine"), value("gone")]).unwrap();
        assert_eq!(text.matches("hex(1):76,00,00,00").count(), 1);
        assert!(!text.contains("Other") && !text.contains("gone"));
        assert_eq!(
            read_value(&lab.hive, &key, "MINE").unwrap(),
            Some((1, vec![b'v', 0, 0, 0]))
        );
        delete_value(&lab.hive, &key, "mine").unwrap();
        delete_value(&lab.hive, &key, "mine").unwrap();
        assert_eq!(reg::values(Root::User, &key).unwrap(), ["Other"]);
        assert!(save("x", &[value("a\nb")]).is_err());
        assert_eq!(inside(&lab.hive, &lab.top).unwrap(), ["run"]);
    }

    #[test]
    fn odd_paths_are_refused() {
        let hive = Hive::User(user_sid().unwrap());
        for bad in [
            "",
            r"\",
            r"\Software",
            r"Software\",
            r"Software\\x",
            "Software\\a\0b",
        ] {
            assert!(read(&hive, bad).is_err(), "{bad:?}");
            assert!(delete(&hive, bad).is_err(), "{bad:?}");
        }
        for bad in ["SOFTWARE", r"SYSTEM\Setup", "SAM", r"SOFTWAREX\y"] {
            assert!(read(&Hive::Machine, bad).is_err(), "{bad}");
        }
        assert!(service_key(r"a\b").is_err() && service_key("").is_err());
        assert_eq!(below(r"software\Foo", "SOFTWARE"), Some("Foo"));
        assert_eq!(below("SOFTWAREFoo", "SOFTWARE"), None);
    }
}
