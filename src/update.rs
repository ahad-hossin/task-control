//! New versions of this program: what `update.txt` says about one, and whether that is to be believed.
//!
//! Everything here comes from the internet, so nothing is used before its signature holds. The
//! signature covers the version, the size and the hash of the program, and what is new in it.
//!
//! For Settings:
//! - `shown` says what there is to see. `None`: nothing at all, not even the switch, since there is
//!   no key yet. `WM_SETTINGS` comes after each change, and `WM_QUERY_DONE` while it downloads. It
//!   checks a signature and reads the registry, so ask it then and not for every frame.
//! - `looked` says when that was found out.
//! - `check` for "Check now": one look, also while updates are off, which they stay.
//! - `switch` for the switch. Switching on looks at once, and off cancels a download.
//! - `start` for the click on "Update now", with `Shown::Ready` or a `Shown::Failed` that has news. Its
//!   error is for the user. If all goes well, the installer closes this copy.
//! - `cancel` while `Shown::Downloading` is not `last`.
//! - `arrived` once after an update: what is new.
//! - `later` for "Later": from then on `Shown::Ready` and `Shown::ByHand` say `later`, which hides
//!   the card and leaves the row.
//!
//! GitHub sees the internet address of who asks, and nothing else.

use std::fmt;
use std::str::FromStr;

use windows::Win32::Security::Cryptography::{
    BCryptDestroyKey, BCryptHash, BCryptImportKeyPair, BCryptVerifySignature,
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
    BCRYPT_FLAGS, BCRYPT_KEY_HANDLE, BCRYPT_SHA256_ALG_HANDLE,
};

use crate::db;
use crate::place::Progress;
use crate::recorder::{lock, Shared, WriterMsg};
use crate::reg::{self, Root};
use crate::setup::{self, STATE_KEY};

pub use load::{cancel, start};
pub(crate) use load::{installing, INSTALLING};
pub(crate) use look::daily;
pub use look::{arrived, check, later, looked, shown, switch, Shown};

pub mod fetch;
pub(crate) mod load;
pub(crate) mod look;
#[cfg(test)]
pub(crate) mod tests;

/// A public key: `x` and `y` of a point on the curve P-256, 32 bytes each.
pub type Key = [u8; 64];

/// The main key and the spare one; what either has signed is valid. Set before the release: without
/// a key there are no updates, and nothing asks the network.
pub const KEYS: &[Key] = &[
    [
        0x24, 0x78, 0x97, 0x21, 0xa9, 0xf8, 0x2c, 0xda, 0x4e, 0x24, 0x11, 0xb3, 0xdc, 0xb3, 0x96,
        0xe3, 0x95, 0x45, 0x40, 0x46, 0x0b, 0xde, 0x9d, 0x91, 0x86, 0xb2, 0x0c, 0xdd, 0x23, 0x3f,
        0xb0, 0x6e, 0x51, 0xfc, 0x34, 0x40, 0x0f, 0xb0, 0xa4, 0xa9, 0x54, 0x05, 0x07, 0x2c, 0x82,
        0x45, 0x1c, 0xc6, 0xdd, 0xd4, 0xc9, 0xef, 0x6e, 0x6b, 0x46, 0x46, 0x15, 0x4d, 0x18, 0x8d,
        0x4d, 0xd6, 0x91, 0xf1,
    ],
    [
        0x41, 0x1c, 0x2c, 0x1f, 0x00, 0x40, 0x52, 0x99, 0x4d, 0xb6, 0x79, 0x8f, 0x66, 0x13, 0x09,
        0x76, 0xf5, 0x81, 0x88, 0xd5, 0xb8, 0x11, 0x38, 0x48, 0x04, 0xaf, 0x31, 0x3c, 0xa2, 0xfe,
        0x20, 0xd7, 0xd5, 0x4b, 0x21, 0xe2, 0x1d, 0xce, 0xf9, 0x74, 0xc8, 0x9c, 0x83, 0xc2, 0x8c,
        0xef, 0xf4, 0x49, 0x21, 0x4f, 0x8e, 0xc7, 0xde, 0x56, 0x15, 0x2f, 0x26, 0x2c, 0x3a, 0xb2,
        0x65, 0xb6, 0x86, 0xb3,
    ],
];

/// Where the versions are. Set before the release, and never changed after it: old copies always ask
/// here.
pub const BASE: &str = "https://github.com/ahad-hossin/task-control-releases/releases/";

/// `update.txt` is never longer.
pub const MAX_NEWS: u64 = 8 * 1024;
/// The program is never larger.
pub const MAX_PROGRAM: u64 = 32 << 20;

const TITLE: &str = "Task Control update 1"; // lang: no

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Of this program.
    pub fn ours() -> Version {
        let ours = env!("CARGO_PKG_VERSION").parse();
        ours.expect("a version of three numbers")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

impl FromStr for Version {
    type Err = ();

    fn from_str(text: &str) -> Result<Version, ()> {
        let parts: Option<Vec<u32>> = text.split('.').map(exact).collect();
        let parts = parts.and_then(|p| p.try_into().ok());
        parts.map(Version).ok_or(())
    }
}

/// What `update.txt` says about a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct News {
    pub version: Version,
    pub size: u64,
    pub sha256: [u8; 32],
    /// The oldest history the new version can take over.
    pub min_schema: i64,
    /// What is new, line by line.
    pub new: Vec<String>,
}

/// Why a version is not offered although its signature holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Not newer than this program, or older than one that was seen before.
    Old,
    /// It cannot take over our history: "Install this version by hand."
    ByHand,
}

/// Reads `update.txt`. `None` unless one of `keys` has signed exactly these bytes.
pub fn verify(text: &[u8], keys: &[Key]) -> Option<News> {
    if text.len() as u64 > MAX_NEWS {
        return None;
    }
    // Line 1 is the signature of all the rest.
    let (signature, rest) = text.split_at_checked(128)?;
    let (signature, signed) = (bytes(signature)?, rest.strip_prefix(b"\n")?);
    if !keys.iter().any(|key| holds(key, signed, &signature)) {
        return None;
    }
    parse(std::str::from_utf8(signed).ok()?)
}

/// Whether the owner of `key` has signed these bytes: ECDSA with SHA-256.
fn holds(key: &Key, signed: &[u8], signature: &[u8; 64]) -> bool {
    // BCRYPT_ECCKEY_BLOB, then the key.
    let mut blob = [0; 72];
    blob[..4].copy_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
    blob[4..8].copy_from_slice(&32u32.to_le_bytes());
    blob[8..].copy_from_slice(key);
    let (mut hash, mut handle) = ([0; 32], BCRYPT_KEY_HANDLE::default());
    let (curve, kind) = (BCRYPT_ECDSA_P256_ALG_HANDLE, BCRYPT_ECCPUBLIC_BLOB);
    // SAFETY: the buffers outlive the calls; the key is destroyed once.
    unsafe {
        if BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, signed, &mut hash).is_err()
            || BCryptImportKeyPair(curve, None, kind, &mut handle, &blob, 0).is_err()
        {
            return false;
        }
        let status = BCryptVerifySignature(handle, None, &hash, signature, BCRYPT_FLAGS(0));
        let _ = BCryptDestroyKey(handle);
        // Not `is_ok`, which takes every code that is no error.
        status.0 == 0
    }
}

/// The signed part. A key this version does not know is skipped, so that later ones can say more;
/// one it knows has to be right.
fn parse(text: &str) -> Option<News> {
    let mut lines = text.strip_suffix('\n')?.split('\n');
    if lines.next()? != TITLE {
        return None;
    }
    let (mut version, mut size, mut sha256, mut min_schema) = (None, None, None, None);
    let mut new = Vec::new();
    for line in lines {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let twice = match key {
            "version" => version.replace(exact(value)?).is_some(),
            "size" => size.replace(exact(value)?).is_some(),
            "sha256" => sha256.replace(bytes(value.as_bytes())?).is_some(),
            "min_schema" => min_schema.replace(exact(value)?).is_some(),
            "new" => {
                if value.is_empty() || value.contains(char::is_control) {
                    return None;
                }
                new.push(value.to_string());
                false
            }
            _ => false,
        };
        if twice {
            return None;
        }
    }
    let size = size.filter(|size| (1..=MAX_PROGRAM).contains(size))?;
    Some(News {
        version: version?,
        size,
        sha256: sha256?,
        min_schema: min_schema?,
        new,
    })
}

/// A value in the one way it is written: no sign, no space, no zero in front.
fn exact<T: FromStr + fmt::Display>(text: &str) -> Option<T> {
    let value: T = text.parse().ok()?;
    (value.to_string() == text).then_some(value)
}

/// Where one request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// By HTTPS. Only the tests know a rule that says no.
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// With what follows the `?`.
    pub path: String,
}

/// Says where an address leads, or `None` if nothing may be asked there.
pub type Rule = fn(&str) -> Option<Address>;

/// The rule for this program, also for each place it is sent on to: GitHub, by HTTPS. The names are
/// not listed one by one, since a new one would cut off every installed copy; what counts is the
/// signature.
pub fn allowed(url: &str) -> Option<Address> {
    let address = split(url.strip_prefix("https://")?, true)?;
    let part = address.host.strip_suffix(".githubusercontent.com");
    let ours = address.host == "github.com"
        || part.is_some_and(|part| part.split('.').all(|name| !name.is_empty()));
    (ours && address.port == 443).then_some(address)
}

/// Takes `host[:port]/path` apart. No user name, and nothing that another program could read in
/// another way.
fn split(rest: &str, secure: bool) -> Option<Address> {
    let (place, path) = rest.split_at(rest.find('/')?);
    let (host, port) = match place.split_once(':') {
        Some((host, port)) => (host, exact(port)?),
        None => (place, if secure { 443 } else { 80 }),
    };
    let named = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
    let plain = |c: char| c.is_ascii_graphic() && c != '\\' && c != '#';
    (!host.is_empty() && host.chars().all(named) && path.chars().all(plain)).then(|| Address {
        secure,
        host: host.to_ascii_lowercase(),
        port,
        path: path.into(),
    })
}

/// Exactly `N` bytes, as small hex digits.
fn bytes<const N: usize>(hex: &[u8]) -> Option<[u8; N]> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0; N];
    if hex.len() != 2 * N {
        return None;
    }
    for (to, two) in out.iter_mut().zip(hex.chunks_exact(2)) {
        *to = digit(two[0])? << 4 | digit(two[1])?;
    }
    Some(out)
}

impl News {
    /// Whether to offer it to a program of version `ours` whose history has `schema`. `seen` is the
    /// highest version that was ever signed by us and seen here, also if it was not offered: an
    /// old `update.txt` must not hide a newer one.
    pub fn offer(&self, ours: Version, seen: Option<Version>, schema: i64) -> Result<(), Refused> {
        if self.version <= ours || seen.is_some_and(|seen| self.version < seen) {
            return Err(Refused::Old);
        }
        if schema < self.min_schema {
            return Err(Refused::ByHand);
        }
        Ok(())
    }
}

// Settings.
/// "1": the user wants to hear of new versions. Anything else is no.
pub const ON: &str = "updates";
/// When GitHub was asked last, in Unix seconds. Not set if it could not be reached.
const LAST: &str = "updates_last";
/// Why the last look did not work, or empty: known also after a restart.
const MISSED: &str = "updates_missed";
/// `update.txt` of the newest version that was offered. It is judged again whenever it is read.
const NEWS: &str = "update_news";
/// "1": updates are off, but the user has looked once, and what was found is shown until the switch
/// is used.
const ONCE: &str = "updates_once";
/// The version that the user does not want to be reminded of.
const LATER: &str = "updates_later";
/// The version whose installation has begun, until its end was seen: by the new copy, or by this one
/// if it did not come to that.
const TRIED: &str = "updates_tried";

/// What is being done about updates now, in `Shared::update`.
#[derive(Default)]
pub struct State {
    now: Now,
    /// The user has cancelled the download.
    cancel: bool,
}

#[derive(Default)]
enum Now {
    #[default]
    Idle,
    /// The user wants a look now. The thread that looks has not begun yet.
    Asked,
    Looking,
    Loading(Progress),
    /// A new version was not installed, and why.
    Failed(String),
    /// The last look did not work, and why.
    NotLooked(String),
}

fn setting(shared: &Shared, key: &str) -> Option<String> {
    lock(&shared.settings).get(key).cloned()
}

/// It holds at once, also while the history cannot be written.
fn set(shared: &Shared, key: &str, value: String) {
    lock(&shared.settings).insert(key.into(), value.clone());
    if let Some(writer) = shared.writer.get() {
        let _ = writer.send(WriterMsg::Setting(key.into(), value));
    }
}

pub(crate) fn is_on(shared: &Shared) -> bool {
    setting(shared, ON).is_some_and(|v| v == "1")
}

/// Whether to say what was found.
fn is_shown(shared: &Shared) -> bool {
    is_on(shared) || setting(shared, ONCE).is_some_and(|v| v == "1")
}

/// The version that was found last, and whether to offer it.
fn offered(shared: &Shared, trust: &Trust) -> Option<(News, Result<(), Refused>)> {
    trust.judge(setting(shared, NEWS)?.as_bytes()).ok()
}

/// The highest version that was seen, a text in `STATE_KEY`.
const SEEN: &str = "UpdateSeen";

/// Whom we believe, and where it is noted what was seen. Tests have keys of their own.
#[derive(Clone, Copy)]
pub struct Trust<'a> {
    pub keys: &'a [Key],
    pub root: Root,
    /// Only administrators may change it.
    pub book: &'a str,
}

impl Trust<'_> {
    pub fn real() -> Trust<'static> {
        #[cfg(test)]
        if let Some(trust) = look::tests::PRETEND.get() {
            return trust;
        }
        Trust {
            keys: KEYS,
            root: Root::Machine,
            book: STATE_KEY,
        }
    }

    /// What `update.txt` says, and whether to offer it to this program. A version counts as seen
    /// as soon as its signature holds, whatever comes of it: otherwise an older one could be
    /// played back later. So it is an error if that cannot be noted.
    pub fn judge(&self, text: &[u8]) -> Result<(News, Result<(), Refused>), String> {
        let news =
            verify(text, self.keys).ok_or(t!("It is not signed by the maker of Task Control."))?;
        let noted = reg::text(self.root, self.book, SEEN).map_err(setup::plain)?;
        let noted: Option<Version> = noted.and_then(|v| v.parse().ok());
        if noted.is_none_or(|noted| noted < news.version) {
            reg::create(self.root, self.book, false)
                .and_then(|_| {
                    let version = news.version.to_string();
                    reg::set_text(self.root, self.book, SEEN, &version)
                })
                .and_then(|()| reg::flush(self.root, self.book))
                .map_err(setup::plain)?;
        }
        let seen = noted.max(Some(news.version));
        let offer = news.offer(Version::ours(), seen, db::VERSION);
        Ok((news, offer))
    }
}
