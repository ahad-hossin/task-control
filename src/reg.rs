//! Registry, 64-bit view. A missing key or value reads as `Ok(None)` or an empty list.

use std::ffi::c_void;

use windows::core::{Owned, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_MORE_DATA,
    ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, E_INVALIDARG, FILETIME, HANDLE, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::SE_REGISTRY_KEY;
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegFlushKey,
    RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegRenameKey, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, KEY_WOW64_64KEY, KEY_WRITE,
    REG_BINARY, REG_CREATED_NEW_KEY, REG_DWORD, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE,
    REG_OPTION_VOLATILE, REG_ROUTINE_FLAGS, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RRF_NOEXPAND,
    RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ,
};

use crate::single::{describe_handle, wide, Sd};

/// Administrators and SYSTEM change it, users read it. Nothing comes from the key above: some of
/// those give full rights to whoever makes a key there.
pub const KEY_SDDL: &str = "O:BAD:P(A;OICI;KA;;;BA)(A;OICI;KA;;;SY)(A;OICI;KR;;;BU)";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Root {
    Machine,
    User,
    /// The hives of all users who are signed in. Keys begin with the SID of one.
    Users,
}

impl Root {
    fn key(self) -> HKEY {
        match self {
            Root::Machine => HKEY_LOCAL_MACHINE,
            Root::User => HKEY_CURRENT_USER,
            Root::Users => HKEY_USERS,
        }
    }
}

pub fn exists(r: Root, key: &str) -> Result<bool> {
    Ok(open(r, key, KEY_READ)?.is_some())
}

/// The key under `Machine` has exactly the owner and the rights that `create` gives.
pub fn is_protected(key: &str) -> Result<bool> {
    let want = Sd::parse(KEY_SDDL).and_then(|sd| sd.describe());
    let key = open(Root::Machine, key, KEY_READ)?;
    let is = key.and_then(|k| describe_handle(HANDLE(k.0), SE_REGISTRY_KEY));
    Ok(is.is_some() && is == want)
}

/// Gives the key another name in the same place, with everything in it and in one step. False: that
/// name is taken, and nothing was changed.
pub fn rename(r: Root, key: &str, new: &str) -> Result<bool> {
    let place = key.rsplit_once('\\').ok_or(E_INVALIDARG)?.0;
    let there = format!(r"{place}\{new}");
    let (key, new) = (wide(key), wide(new));
    // SAFETY: both names end with NUL.
    match unsafe { RegRenameKey(r.key(), PCWSTR(key.as_ptr()), PCWSTR(new.as_ptr())) } {
        ERROR_SUCCESS => Ok(true),
        // Windows says "access denied" when the name is taken.
        ERROR_ACCESS_DENIED if exists(r, &there)? => Ok(false),
        e => Err(e.into()),
    }
}

/// `REG_EXPAND_SZ` is returned as it is, not expanded.
pub fn text(r: Root, key: &str, name: &str) -> Result<Option<String>> {
    let types = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    Ok(get(r, key, name, types)?.map(|b| {
        let units = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
        String::from_utf16_lossy(&units.take_while(|&u| u != 0).collect::<Vec<_>>())
    }))
}

/// The lines of a `REG_MULTI_SZ`, with the empty ones between them.
pub fn texts(r: Root, key: &str, name: &str) -> Result<Vec<String>> {
    let bytes = get(r, key, name, RRF_RT_REG_MULTI_SZ)?.unwrap_or_default();
    let units = bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b));
    let units: Vec<_> = units.collect();
    Ok(units
        .split(|&u| u == 0)
        .map(String::from_utf16_lossy)
        .collect())
}

/// A `REG_MULTI_SZ` as it is, without the zeros at its end. Not there is the same as empty.
pub fn list(r: Root, key: &str, name: &str) -> Result<Vec<u16>> {
    let bytes = get(r, key, name, RRF_RT_REG_MULTI_SZ)?.unwrap_or_default();
    let units = bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b));
    let mut units: Vec<u16> = units.collect();
    units.truncate(units.iter().rposition(|&u| u != 0).map_or(0, |i| i + 1));
    Ok(units)
}

/// Writes what `list` reads.
pub fn set_list(r: Root, key: &str, name: &str, v: &[u16]) -> Result<()> {
    let end: &[u16] = if v.is_empty() { &[0] } else { &[0, 0] };
    let v: Vec<u8> = v.iter().chain(end).flat_map(|u| u.to_le_bytes()).collect();
    set(r, key, name, REG_MULTI_SZ, &v)
}

pub fn number(r: Root, key: &str, name: &str) -> Result<Option<u32>> {
    let Some(b) = get(r, key, name, RRF_RT_REG_DWORD)? else {
        return Ok(None);
    };
    let b = b.try_into().map_err(|_| ERROR_INVALID_DATA)?;
    Ok(Some(u32::from_le_bytes(b)))
}

pub fn bytes(r: Root, key: &str, name: &str) -> Result<Option<Vec<u8>>> {
    get(r, key, name, RRF_RT_REG_BINARY)
}

/// A value of another type than `types` is an error.
fn get(r: Root, key: &str, name: &str, types: REG_ROUTINE_FLAGS) -> Result<Option<Vec<u8>>> {
    let Some(key) = open(r, key, KEY_READ)? else {
        return Ok(None);
    };
    let name = wide(name);
    let mut buf = vec![0u8; 256];
    loop {
        let mut len = buf.len() as u32;
        let to = Some(buf.as_mut_ptr() as *mut c_void);
        // SAFETY: `len` is the size of `buf`, and `name` ends with NUL.
        let e = unsafe {
            RegGetValueW(
                *key,
                None,
                PCWSTR(name.as_ptr()),
                types,
                None,
                to,
                Some(&mut len),
            )
        };
        match e {
            ERROR_SUCCESS => {
                buf.truncate(len as usize);
                return Ok(Some(buf));
            }
            ERROR_FILE_NOT_FOUND => return Ok(None),
            // Another program may make it longer between two calls, so never less than double.
            ERROR_MORE_DATA => buf = vec![0; (len as usize).max(buf.len() * 2)],
            e => return Err(e.into()),
        }
    }
}

/// Makes the key, or opens it if it is there. True: it is new. A new key under `Machine` gets the
/// rights `KEY_SDDL`; one that was there keeps its own. Windows drops a `volatile` key at restart.
pub fn create(r: Root, key: &str, volatile: bool) -> Result<bool> {
    let name = wide(key);
    let sd = (r == Root::Machine)
        .then(|| Sd::parse(KEY_SDDL).ok_or(E_INVALIDARG))
        .transpose()?;
    let sa = sd.as_ref().map(Sd::attributes);
    let kind = if volatile {
        REG_OPTION_VOLATILE
    } else {
        REG_OPTION_NON_VOLATILE
    };
    let (mut made, mut new) = (HKEY::default(), Default::default());
    // SAFETY: `sa` points into `sd`, which lives to the end of the function.
    unsafe {
        RegCreateKeyExW(
            r.key(),
            PCWSTR(name.as_ptr()),
            None,
            None,
            kind,
            KEY_READ | KEY_WRITE | KEY_WOW64_64KEY,
            sa.as_ref().map(|sa| sa as *const _),
            &mut made,
            Some(&mut new),
        )
        .ok()?;
        drop(Owned::new(made));
    }
    Ok(new == REG_CREATED_NEW_KEY)
}

/// The key has to be there; see `create`.
pub fn set_text(r: Root, key: &str, name: &str, v: &str) -> Result<()> {
    let v: Vec<u8> = wide(v).iter().flat_map(|u| u.to_le_bytes()).collect();
    set(r, key, name, REG_SZ, &v)
}

pub fn set_number(r: Root, key: &str, name: &str, v: u32) -> Result<()> {
    set(r, key, name, REG_DWORD, &v.to_le_bytes())
}

pub fn set_bytes(r: Root, key: &str, name: &str, v: &[u8]) -> Result<()> {
    set(r, key, name, REG_BINARY, v)
}

fn set(r: Root, key: &str, name: &str, kind: REG_VALUE_TYPE, v: &[u8]) -> Result<()> {
    let key = open(r, key, KEY_WRITE)?.ok_or(ERROR_FILE_NOT_FOUND)?;
    let name = wide(name);
    // SAFETY: `name` ends with NUL.
    unsafe { RegSetValueExW(*key, PCWSTR(name.as_ptr()), None, kind, Some(v)).ok() }
}

/// Returns when what was written to the key is on the disk and outlasts a power cut.
pub fn flush(r: Root, key: &str) -> Result<()> {
    let key = open(r, key, KEY_READ)?.ok_or(ERROR_FILE_NOT_FOUND)?;
    // SAFETY: the key is open.
    unsafe { RegFlushKey(*key) }.ok()
}

/// Names of the values.
pub fn values(r: Root, key: &str) -> Result<Vec<String>> {
    names(r, key, |key, i, name, len| {
        // SAFETY: `len` is the size of the buffer behind `name`.
        unsafe { RegEnumValueW(key, i, Some(name), len, None, None, None, None) }
    })
}

pub fn subkeys(r: Root, key: &str) -> Result<Vec<String>> {
    names(r, key, |key, i, name, len| {
        // SAFETY: as in `values`.
        unsafe { RegEnumKeyExW(key, i, Some(name), len, None, None, None, None) }
    })
}

/// When a value or a key directly in it was last written, added or taken away. In 100 ns since 1601.
pub fn written(r: Root, key: &str) -> Result<Option<u64>> {
    let Some(key) = open(r, key, KEY_READ)? else {
        return Ok(None);
    };
    let mut t = FILETIME::default();
    // SAFETY: the key is open, and `t` outlives the call.
    unsafe {
        RegQueryInfoKeyW(
            *key,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&mut t),
        )
    }
    .ok()?;
    Ok(Some(
        u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime),
    ))
}

fn names(
    r: Root,
    key: &str,
    next: impl Fn(HKEY, u32, PWSTR, &mut u32) -> WIN32_ERROR,
) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let Some(key) = open(r, key, KEY_READ)? else {
        return Ok(names);
    };
    let mut buf = vec![0u16; 16_384]; // the longest name of a value, and its NUL
    loop {
        let mut len = buf.len() as u32;
        match next(*key, names.len() as u32, PWSTR(buf.as_mut_ptr()), &mut len) {
            ERROR_SUCCESS => names.push(String::from_utf16_lossy(&buf[..len as usize])),
            ERROR_NO_MORE_ITEMS => return Ok(names),
            e => return Err(e.into()),
        }
    }
}

/// Already gone is fine.
pub fn delete_value(r: Root, key: &str, name: &str) -> Result<()> {
    let Some(key) = open(r, key, KEY_WRITE)? else {
        return Ok(());
    };
    let name = wide(name);
    // SAFETY: `name` ends with NUL.
    gone(unsafe { RegDeleteValueW(*key, PCWSTR(name.as_ptr())) })
}

/// With everything in it. Already gone is fine.
pub fn delete_key(r: Root, key: &str) -> Result<()> {
    // An empty name would mean everything below the root.
    if key.is_empty() || key.starts_with('\\') || key.ends_with('\\') {
        return Err(E_INVALIDARG.into());
    }
    let key = wide(key);
    // SAFETY: `key` ends with NUL.
    gone(unsafe { RegDeleteTreeW(r.key(), PCWSTR(key.as_ptr())) })
}

fn gone(e: WIN32_ERROR) -> Result<()> {
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    e.ok()
}

fn open(r: Root, key: &str, access: REG_SAM_FLAGS) -> Result<Option<Owned<HKEY>>> {
    let key = wide(key);
    let mut h = HKEY::default();
    // SAFETY: `key` ends with NUL, and the handle is closed once.
    unsafe {
        let path = PCWSTR(key.as_ptr());
        match RegOpenKeyExW(r.key(), path, None, access | KEY_WOW64_64KEY, &mut h) {
            ERROR_SUCCESS => Ok(Some(Owned::new(h))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        let top = format!(r"Software\Task Control Test {}", std::process::id());
        let key = format!(r"{top}\a");
        let u = Root::User;
        assert_eq!(text(u, &key, "t").unwrap(), None);
        assert!(!exists(u, &key).unwrap());
        assert_eq!(written(u, &key).unwrap(), None);
        assert!(values(u, &key).unwrap().is_empty());
        assert!(set_text(u, &key, "t", "x").is_err());
        assert!(create(u, &key, true).unwrap());
        assert!(!create(u, &key, true).unwrap());
        assert!(exists(u, &key).unwrap());

        let long = "long ".repeat(500);
        for v in ["", "%windir% ünï", &long] {
            set_text(u, &key, "t", v).unwrap();
            assert_eq!(text(u, &key, "t").unwrap().as_deref(), Some(v));
        }
        set_number(u, &key, "n", 7).unwrap();
        assert_eq!(number(u, &key, "n").unwrap(), Some(7));
        assert!(text(u, &key, "n").is_err() && number(u, &key, "t").is_err());
        set_bytes(u, &key, "b", &[3, 0, 0]).unwrap();
        assert_eq!(bytes(u, &key, "b").unwrap(), Some(vec![3, 0, 0]));
        for v in ["", "one", "one\0two", "one\0\0three"] {
            let v: Vec<u16> = v.encode_utf16().collect();
            set_list(u, &key, "l", &v).unwrap();
            assert_eq!(list(u, &key, "l").unwrap(), v);
        }
        assert!(list(u, &key, "missing").unwrap().is_empty() && list(u, &key, "t").is_err());
        delete_value(u, &key, "l").unwrap();
        let mut names = values(u, &key).unwrap();
        names.sort();
        assert_eq!(names, ["b", "n", "t"]);
        assert_eq!(subkeys(u, &top).unwrap(), ["a"]);
        let before = written(u, &top).unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        create(u, &format!(r"{top}\new"), true).unwrap();
        assert!(written(u, &top).unwrap().unwrap() > before);

        delete_value(u, &key, "n").unwrap();
        delete_value(u, &key, "n").unwrap();
        assert_eq!(number(u, &key, "n").unwrap(), None);
        for bad in ["", r"\", r"Software\"] {
            assert!(delete_key(u, bad).is_err(), "{bad}");
        }
        let other = format!(r"{top}\b?");
        assert!(rename(u, &key, "b?").unwrap());
        assert!(!exists(u, &key).unwrap());
        assert_eq!(bytes(u, &other, "b").unwrap(), Some(vec![3, 0, 0]));
        create(u, &key, true).unwrap();
        assert!(!rename(u, &other, "A").unwrap() && exists(u, &other).unwrap());
        assert!(values(u, &key).unwrap().is_empty());
        assert!(rename(u, &format!(r"{top}\none"), "c").is_err());

        delete_key(u, &top).unwrap();
        delete_key(u, &top).unwrap();
        assert!(subkeys(u, &top).unwrap().is_empty());
    }
}
