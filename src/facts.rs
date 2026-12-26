//! What a program file is: name, company, signature, hash, version. A3.
//!
//! Stub: the name and company the file claims, and nothing about its signature.

use crate::apps::{self, AppMeta};

/// Result of the signature check. The numbers are stored; `Unknown` is stored as NULL.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Sign {
    /// Not checked yet, or the file could not be read.
    #[default]
    Unknown = 0,
    Valid = 1,
    /// The file has no signature.
    None = 2,
    /// There is one and it does not hold.
    Bad = 3,
}

impl Sign {
    /// From the database. A number this version does not know is `Unknown`.
    pub fn from_stored(n: Option<i64>) -> Sign {
        match n {
            Some(1) => Sign::Valid,
            Some(2) => Sign::None,
            Some(3) => Sign::Bad,
            _ => Sign::Unknown,
        }
    }

    pub fn stored(self) -> Option<i64> {
        (self != Sign::Unknown).then_some(self as i64)
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Facts {
    pub name: String,
    /// What the file claims. Proves nothing.
    pub company: String,
    /// Size and modified time (Unix seconds) of the content the rest was read from.
    pub size: u64,
    pub mtime: i64,
    pub sign: Sign,
    /// Name in the certificate, only with `Sign::Valid`.
    pub signer: String,
    pub country: String,
    /// Store package family name.
    pub package: String,
    pub sha256: Option<[u8; 32]>,
    pub version: String,
}

/// For the details panel. Not stored.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct More {
    pub product: String,
    pub description: String,
    pub copyright: String,
    /// Unix seconds.
    pub created: Option<i64>,
}

/// Blocks for as long as reading the whole file takes. Helper threads only, never under a lock.
pub fn read(path: &str) -> Facts {
    let (name, company, size, mtime) = apps::resolve_info(path);
    Facts {
        name,
        company,
        size,
        mtime,
        ..Facts::default()
    }
}

/// Blocks as `read` does.
pub fn more(_path: &str) -> More {
    More::default()
}

/// True when both are `Valid` with the same signer, or belong to the same package family.
pub fn same_maker(_a: &AppMeta, _b: &AppMeta) -> bool {
    false
}
