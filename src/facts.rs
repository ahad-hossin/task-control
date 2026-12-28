//! What a program file is: name, company, signature, hash, version. A3.
//!
//! `Valid` comes only from a check that Windows passed, of the file or of the package it is in, and
//! `None` only when both the file and the catalogs of Windows were really looked at. Every error on
//! the way is `Unknown`.
//!
//! Nothing here uses the network: revocation is not checked, and certificates that are missing on
//! this PC are not fetched. Files on the network are not read at all, as Windows would sign in there.

use std::fs::{File, Metadata};
use std::io::{ErrorKind, Read, Seek};
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Cryptography::Catalog::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Security::WinTrust::*;
use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

use crate::apps::{self, AppMeta};
use crate::open;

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
    let mut facts = Facts {
        name,
        company,
        size,
        mtime,
        ..Facts::default()
    };
    // A bare name, or no such file. Neither is given to a file function.
    if (size, mtime) == (0, 0) {
        return facts;
    }
    if let Some(block) = apps::version_block(path) {
        facts.version = version(&block);
    }
    if let Some((sha256, seal, package)) = check(path, (size, mtime)) {
        facts.sha256 = Some(sha256);
        facts.sign = seal.sign;
        facts.signer = seal.signer;
        facts.country = seal.country;
        facts.package = package;
    }
    facts
}

/// Blocks as `read` does.
pub fn more(path: &str) -> More {
    // Also keeps a bare name from being looked for in the current folder.
    if apps::file_stamp(path).is_none() {
        return More::default();
    }
    let keys = ["ProductName", "FileDescription", "LegalCopyright"];
    let block = apps::version_block(path).unwrap_or_default();
    let [product, description, copyright] = apps::version_texts(&block, keys);
    let created = open::look(path).and_then(|md| md.created());
    More {
        product,
        description,
        copyright,
        created: created.ok().map(apps::unix),
    }
}

/// True when both are `Valid` with the same signer, or belong to the same package family.
pub fn same_maker(a: &AppMeta, b: &AppMeta) -> bool {
    let signed = a.sign == Sign::Valid && b.sign == Sign::Valid;
    (signed && !a.signer.is_empty() && a.signer == b.signer)
        || (!a.package.is_empty() && a.package.eq_ignore_ascii_case(&b.package))
}

/// The file version as Explorer shows it, or the text of that name if there are no numbers.
fn version(block: &[u8]) -> String {
    // VS_FIXEDFILEINFO always follows the header of the block.
    let at = |i: usize| {
        let b = block.get(i..i + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let (Some(0xFEEF_04BD), Some(hi), Some(lo), product) = (at(40), at(48), at(52), at(56)) else {
        return apps::version_texts(block, ["FileVersion"]).concat();
    };
    if (hi, lo) == (0, 0) {
        return apps::version_texts(block, ["FileVersion"]).concat();
    }
    // Windows tells a program without a manifest that its own files are 6.2 and not 10.0.
    let hi = if (hi, product) == (6 << 16 | 2, Some(10 << 16)) {
        10 << 16
    } else {
        hi
    };
    let (a, b, c, d) = (hi >> 16, hi & 0xFFFF, lo >> 16, lo & 0xFFFF);
    format!("{a}.{b}.{c}.{d}")
}

/// What a signature check found. The names are empty unless `sign` is `Valid`.
#[derive(Default)]
struct Seal {
    sign: Sign,
    signer: String,
    country: String,
    /// The content is not what was signed.
    changed: bool,
}

impl From<Sign> for Seal {
    fn from(sign: Sign) -> Seal {
        Seal {
            sign,
            ..Seal::default()
        }
    }
}

/// Hash, signature and package family, all from one handle. `None` when the file cannot be read,
/// or when it is not, or no longer, the content that `stamp` is from.
fn check(path: &str, stamp: (u64, i64)) -> Option<([u8; 32], Seal, String)> {
    // Shares everything: an update of the program is not held up.
    let mut file = open::local(path, 7).ok()?.0;
    let same = |md: Metadata| apps::stamp_of(&md) == Some(stamp) && !apps::is_remote(&md);
    if !same(file.metadata().ok()?) {
        return None;
    }
    let sha256 = sha256(&mut file)?;
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut seal = embedded(&mut file, &wide);
    // Most files of Windows, and many drivers, are signed in a catalog. Old ones only by SHA-1.
    for algorithm in [w!("SHA256"), w!("SHA1")] {
        if seal.sign == Sign::None {
            seal = in_catalogs(&mut file, &wide, algorithm);
        }
    }
    let mut package = String::new();
    if let Some((family, signed)) = final_path(&file).and_then(|p| package_of(&p)) {
        package = family;
        // Windows has checked the package as a whole, so a missing, foreign or unverifiable signature of one file
        // says nothing against it. The signer stays empty: the company is only what the file claims.
        if signed && seal.sign != Sign::Valid && !seal.changed {
            seal = Sign::Valid.into();
        }
    }
    let still = same(file.metadata().ok()?) && apps::file_stamp(path) == Some(stamp);
    still.then_some((sha256, seal, package))
}

/// The hash alone. `NotFound`: the file is gone. Any other error, also for one with more than `most`
/// bytes, says that it is not known what is in it now.
pub(crate) fn content(path: &str, most: u64) -> std::io::Result<[u8; 32]> {
    let mut file = open::local(path, 7)?.0;
    let md = file.metadata()?;
    let readable = md.len() <= most && !apps::is_remote(&md);
    let hash = readable.then(|| sha256(&mut file)).flatten();
    hash.ok_or_else(|| ErrorKind::Other.into())
}

pub(crate) fn sha256(file: &mut File) -> Option<[u8; 32]> {
    let mut hash = BCRYPT_HASH_HANDLE::default();
    let mut out = [0u8; 32];
    let mut buf = vec![0u8; 256 * 1024];
    // SAFETY: the hash object is made here, used only here and destroyed once.
    unsafe {
        BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, None, None, 0)
            .ok()
            .ok()?;
        let mut feed = || loop {
            match file.read(&mut buf).ok()? {
                0 => return BCryptFinishHash(hash, &mut out, 0).ok().ok(),
                n => BCryptHashData(hash, &buf[..n], 0).ok().ok()?,
            }
        };
        let done = feed();
        let _ = BCryptDestroyHash(hash);
        done?;
    }
    Some(out)
}

/// The signature inside the file. `None` if it has none.
fn embedded(file: &mut File, path: &[u16]) -> Seal {
    if file.rewind().is_err() {
        return Seal::default();
    }
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        ..Default::default()
    };
    // SAFETY: `info` and what it points to outlive the call.
    unsafe { verify(WTD_CHOICE_FILE, WINTRUST_DATA_0 { pFile: &mut info }) }
}

struct Catalogs(isize);
impl Drop for Catalogs {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: the context is ours and is released once.
            let _ = unsafe { CryptCATAdminReleaseContext(self.0, 0) };
        }
    }
}

/// The signature of a catalog that names the file. `None` if Windows says there is no such catalog.
fn in_catalogs(file: &mut File, path: &[u16], algorithm: PCWSTR) -> Seal {
    let mut admin = Catalogs(0);
    let mut hash = [0u8; 64];
    let mut len = hash.len() as u32;
    let handle = HANDLE(file.as_raw_handle());
    let mut worst = Sign::None;
    if file.rewind().is_err() {
        return Seal::default();
    }
    // SAFETY: every buffer is given with its size; `info` and what it points to outlive `verify`.
    // The search releases the entry before; the one it stops at is released here.
    unsafe {
        if CryptCATAdminAcquireContext2(&mut admin.0, None, algorithm, None, None).is_err() {
            return Seal::default();
        }
        let out = Some(hash.as_mut_ptr());
        if CryptCATAdminCalcHashFromFileHandle2(admin.0, handle, &mut len, out, None).is_err() {
            return Seal::default();
        }
        let hash = &mut hash[..len as usize];
        let tag: String = hash.iter().map(|b| format!("{b:02X}")).collect();
        let tag: Vec<u16> = tag.encode_utf16().chain([0]).collect();
        let mut entry = 0;
        loop {
            SetLastError(NO_ERROR);
            entry = CryptCATAdminEnumCatalogFromHash(admin.0, hash, None, Some(&mut entry));
            if entry == 0 {
                let end = GetLastError() == ERROR_NOT_FOUND;
                return if end { worst } else { Sign::Unknown }.into();
            }
            let mut catalog = CATALOG_INFO {
                cbStruct: size_of::<CATALOG_INFO>() as u32,
                ..Default::default()
            };
            let mut seal = Seal::default();
            if CryptCATCatalogInfoFromContext(entry, &mut catalog, 0).is_ok() {
                let mut info = WINTRUST_CATALOG_INFO {
                    cbStruct: size_of::<WINTRUST_CATALOG_INFO>() as u32,
                    pcwszCatalogFilePath: PCWSTR(catalog.wszCatalogFile.as_ptr()),
                    pcwszMemberTag: PCWSTR(tag.as_ptr()),
                    pcwszMemberFilePath: PCWSTR(path.as_ptr()),
                    hMemberFile: handle,
                    pbCalculatedFileHash: hash.as_mut_ptr(),
                    cbCalculatedFileHash: hash.len() as u32,
                    hCatAdmin: admin.0,
                    ..Default::default()
                };
                let subject = WINTRUST_DATA_0 {
                    pCatalog: &mut info,
                };
                seal = verify(WTD_CHOICE_CATALOG, subject);
            }
            match seal.sign {
                Sign::Valid => {
                    let _ = CryptCATAdminReleaseCatalogContext(admin.0, entry, 0);
                    return seal;
                }
                Sign::Bad if worst != Sign::Unknown => worst = Sign::Bad,
                // A catalog that names the file but cannot be checked.
                _ => worst = Sign::Unknown,
            }
        }
    }
}

/// Asks Windows, without a window and without the network.
///
/// # Safety
/// `subject` must be of the kind `choice` names and point to valid data.
unsafe fn verify(choice: WINTRUST_DATA_UNION_CHOICE, subject: WINTRUST_DATA_0) -> Seal {
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: choice,
        Anonymous: subject,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_NONE | WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let nobody = HWND(INVALID_HANDLE_VALUE.0);
    SetLastError(NO_ERROR);
    let result = WinVerifyTrust(nobody, &mut action, (&raw mut data).cast());
    let last = GetLastError().0;
    let mut seal: Seal = judge(HRESULT(result), HRESULT(last as i32)).into();
    seal.changed = HRESULT(result) == TRUST_E_BAD_DIGEST;
    if seal.sign == Sign::Valid {
        (seal.signer, seal.country) = signer(data.hWVTStateData).unwrap_or_default();
    }
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    WinVerifyTrust(nobody, &mut action, (&raw mut data).cast());
    seal
}

/// Name and country in the certificate that signed.
///
/// # Safety
/// `state` must come from a check that has not been closed.
unsafe fn signer(state: HANDLE) -> Option<(String, String)> {
    let checked = WTHelperProvDataFromStateData(state);
    if checked.is_null() {
        return None;
    }
    let signer = WTHelperGetProvSignerFromChain(checked, 0, false, 0);
    if signer.is_null() {
        return None;
    }
    let cert = WTHelperGetProvCertFromChain(signer, 0).as_ref()?.pCert;
    if cert.is_null() {
        return None;
    }
    let text = |kind, what| {
        let mut buf = [0u16; 512];
        // The length counts the NUL.
        let n = CertGetNameStringW(cert, kind, 0, what, Some(&mut buf)) as usize;
        let text = String::from_utf16_lossy(&buf[..n.saturating_sub(1)]);
        apps::clean(&text, apps::MAX_NAME)
    };
    let country = Some(szOID_COUNTRY_NAME.0.cast());
    Some((
        text(CERT_NAME_SIMPLE_DISPLAY_TYPE, None),
        text(CERT_NAME_ATTR_TYPE, country),
    ))
}

/// The result of `WinVerifyTrust` and the last error after it.
fn judge(result: HRESULT, last: HRESULT) -> Sign {
    // CRYPT_E_ASN1_*: the signature is not even readable.
    let asn1 = result.0 as u32 >> 12 == 0x80093;
    match result {
        S_OK => Sign::Valid,
        TRUST_E_NOSIGNATURE if last == TRUST_E_NOSIGNATURE => Sign::None,
        TRUST_E_BAD_DIGEST
        | TRUST_E_CERT_SIGNATURE
        | TRUST_E_MALFORMED_SIGNATURE
        | TRUST_E_NO_SIGNER_CERT
        | TRUST_E_COUNTER_SIGNER
        | TRUST_E_TIME_STAMP
        | TRUST_E_BASIC_CONSTRAINTS
        | TRUST_E_EXPLICIT_DISTRUST
        | TRUST_E_SUBJECT_NOT_TRUSTED
        | CRYPT_E_BAD_MSG
        | CERT_E_EXPIRED
        | CERT_E_REVOKED
        | CERT_E_UNTRUSTEDROOT
        | CERT_E_UNTRUSTEDTESTROOT
        | CERT_E_UNTRUSTEDCA
        | CERT_E_WRONG_USAGE
        | CERT_E_PURPOSE
        | CERT_E_MALFORMED => Sign::Bad,
        _ if asn1 => Sign::Bad,
        // Among them CERT_E_CHAINING: a certificate in between is missing on this PC, and only the
        // network could tell more.
        _ => Sign::Unknown,
    }
}

/// Where the open file really is, with links and short names resolved.
fn final_path(file: &File) -> Option<String> {
    let mut buf = vec![0u16; 32 * 1024];
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: the handle is open.
    let n = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    let path = String::from_utf16(buf.get(..n)?).ok()?;
    Some(path.strip_prefix(r"\\?\").unwrap_or(&path).to_string())
}

/// Package family of a file below `WindowsApps`, where only Windows can write, and whether the
/// package is signed. A folder of that name anywhere else gives nothing.
fn package_of(path: &str) -> Option<(String, bool)> {
    // SAFETY: the text is NUL-terminated, copied, and freed once.
    let programs = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        s.ok()?
    };
    let root = format!(r"{programs}\WindowsApps\");
    let (start, rest) = path.split_at_checked(root.len())?;
    let (folder, _) = rest.split_once('\\')?;
    if !start.eq_ignore_ascii_case(&root) {
        return None;
    }
    // With administrator rights a package without a signature can be installed too.
    let signature = Path::new(&root).join(folder).join("AppxSignature.p7x");
    Some((family(folder)?, signature.is_file()))
}

/// `Name_Version_Architecture_Resource_Publisher` to `Name_Publisher`.
fn family(folder: &str) -> Option<String> {
    let parts: Vec<_> = folder.split('_').collect();
    match parts[..] {
        [name, _, _, _, publisher] if !name.is_empty() && publisher.len() == 13 => {
            Some(format!("{name}_{publisher}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::process::CommandExt;
    use std::time::Instant;
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};
    use windows::Win32::System::Threading::*;

    fn windows_file(name: &str) -> String {
        format!(r"{}\{name}", std::env::var("SystemRoot").unwrap())
    }

    /// A file in a folder of its own, which is removed at the end.
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new(name: &str, content: &[u8]) -> Temp {
            let folder = format!("tc-facts-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a.exe"), content).unwrap();
            Temp(dir.join("a.exe"))
        }
        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn seal_inside(path: &str) -> Seal {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        embedded(&mut File::open(path).unwrap(), &wide)
    }

    /// Content of a file of Windows that carries its own signature.
    fn signed_file() -> Vec<u8> {
        let names = [
            "explorer.exe",
            r"System32\ntdll.dll",
            r"System32\kernel32.dll",
            r"System32\wintrust.dll",
            r"System32\ntoskrnl.exe",
        ];
        let mut paths = names.iter().map(|n| windows_file(n));
        let path = paths.find(|p| seal_inside(p).sign == Sign::Valid);
        std::fs::read(path.expect("no file with a signature inside")).unwrap()
    }

    #[test]
    fn signed_in_a_catalog() {
        let cmd = windows_file(r"System32\cmd.exe");
        assert_eq!(seal_inside(&cmd).sign, Sign::None);
        let f = read(&cmd);
        assert_eq!(f.sign, Sign::Valid);
        assert!(f.signer.starts_with("Microsoft"), "{}", f.signer);
        assert_eq!((f.country.as_str(), f.package.as_str()), ("US", ""));
        assert!(f.version.starts_with("10.0."), "{}", f.version);
        assert_eq!(Some((f.size, f.mtime)), apps::file_stamp(&cmd));
        let m = more(&cmd);
        assert!(m.product.contains("Windows") && !m.copyright.is_empty());
        assert!(!m.description.is_empty() && m.created.is_some());
    }

    #[test]
    fn not_signed() {
        let f = read(std::env::current_exe().unwrap().to_str().unwrap());
        assert_eq!((f.sign, f.signer.as_str()), (Sign::None, ""));
        assert!(f.sha256.is_some());
    }

    #[test]
    fn changed_after_signing() {
        let mut content = signed_file();
        let whole = Temp::new("whole", &content);
        assert_eq!(read(whole.path()).sign, Sign::Valid);
        // Cut short, as by a download that broke off: neither signed nor "not signed".
        let half = Temp::new("half", &content[..content.len() / 2]);
        let f = read(half.path());
        assert_eq!((f.sign, f.signer.as_str()), (Sign::Unknown, ""));
        assert!(f.sha256.is_some());
        content[0x1800] ^= 1;
        let f = read(Temp::new("changed", &content).path());
        assert_eq!((f.sign, f.signer.as_str()), (Sign::Bad, ""));
    }

    /// The owner of a file can make every ordinary open of it wait for ever.
    #[test]
    fn a_held_file_is_unknown_and_not_waited_for() {
        let file = Temp::new("held", &signed_file());
        let path = file.path().to_string();
        let held = crate::open::tests::hold(Path::new(&path)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let theirs = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send((read(&theirs), content(&theirs, u64::MAX).is_err()));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(10));
        drop(held);
        let (f, refused) = got.expect("it waited");
        // Not "unsigned", which would be said of a program that nobody has signed.
        assert_eq!((f.sign, f.sha256, refused), (Sign::Unknown, None, true));
        let f = read(&path);
        assert_eq!((f.sign, f.sha256.is_some()), (Sign::Valid, true));
        assert_eq!(content(&path, u64::MAX).ok(), f.sha256);
        assert!(content(&path, f.size - 1).is_err());
        assert_eq!(
            content(r"C:\no such.exe", 9).unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn unreadable_is_unknown() {
        for path in [r"C:\no such folder\a.exe", "cmd.exe", "System", "", "C:\\"] {
            let f = read(path);
            assert_eq!((f.sign, f.sha256, f.size), (Sign::Unknown, None, 0));
            assert_eq!(more(path), More::default());
        }
        let t = Temp::new("locked", b"abc");
        let stamp = apps::file_stamp(t.path()).unwrap();
        let mut only = File::options();
        let lock = only.read(true).share_mode(0).open(t.path()).unwrap();
        let f = read(t.path());
        assert_eq!((f.sign, f.sha256), (Sign::Unknown, None));
        assert_eq!((f.size, f.mtime), stamp);
        drop(lock);
        // Another content than the one the stamp is from.
        assert!(check(t.path(), (stamp.0, stamp.1 - 1)).is_none());
        assert!(check(t.path(), stamp).is_some());
        // Not a program, so no signature could be looked for.
        assert_eq!(read(t.path()).sign, Sign::Unknown);
    }

    #[test]
    fn online_only_is_not_downloaded() {
        let t = Temp::new("away", b"abc");
        let path = HSTRING::from(t.path());
        // SAFETY: `path` outlives the call.
        unsafe { SetFileAttributesW(&path, FILE_ATTRIBUTE_OFFLINE) }.unwrap();
        let f = read(t.path());
        assert_eq!((f.sign, f.sha256, f.size), (Sign::Unknown, None, 3));
        assert_eq!(apps::version_block(t.path()), None);
    }

    #[test]
    fn known_hashes() {
        let hex = |content: &[u8]| {
            let hash = read(Temp::new("hash", content).path()).sha256.unwrap();
            hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(
            hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // More than one piece.
        assert_eq!(
            hex(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn verdicts() {
        let other = HRESULT(ERROR_READ_FAULT.0 as i32);
        for (result, last, sign) in [
            (S_OK, S_OK, Sign::Valid),
            (TRUST_E_NOSIGNATURE, TRUST_E_NOSIGNATURE, Sign::None),
            (TRUST_E_NOSIGNATURE, other, Sign::Unknown),
            (TRUST_E_NOSIGNATURE, S_OK, Sign::Unknown),
            (TRUST_E_BAD_DIGEST, other, Sign::Bad),
            (CERT_E_EXPIRED, other, Sign::Bad),
            (CERT_E_UNTRUSTEDROOT, other, Sign::Bad),
            (CRYPT_E_ASN1_BADTAG, other, Sign::Bad),
            (CERT_E_CHAINING, other, Sign::Unknown),
            (TRUST_E_PROVIDER_UNKNOWN, other, Sign::Unknown),
            (TRUST_E_SUBJECT_FORM_UNKNOWN, other, Sign::Unknown),
            (CRYPT_E_FILE_ERROR, other, Sign::Unknown),
            (E_OUTOFMEMORY, other, Sign::Unknown),
            // A success code that is not the one for "holds".
            (S_FALSE, other, Sign::Unknown),
        ] {
            assert_eq!(judge(result, last), sign, "{result:?} {last:?}");
        }
    }

    #[test]
    fn makers() {
        let app = |sign, signer: &str, package: &str| AppMeta {
            publisher: "Company".into(),
            sign,
            signer: signer.into(),
            package: package.into(),
            ..AppMeta::default()
        };
        let a = app(Sign::Valid, "A", "");
        assert!(same_maker(&a, &a));
        assert!(!same_maker(&a, &app(Sign::Valid, "B", "")));
        for sign in [Sign::Unknown, Sign::None, Sign::Bad] {
            let b = app(sign, "A", "");
            assert!(!same_maker(&a, &b) && !same_maker(&b, &b));
        }
        let nameless = app(Sign::Valid, "", "");
        assert!(!same_maker(&nameless, &nameless));
        let store = app(Sign::Valid, "", "App_8wekyb3d8bbwe");
        assert!(same_maker(
            &store,
            &app(Sign::Unknown, "", "app_8wekyb3d8bbwe")
        ));
        assert!(!same_maker(&store, &nameless));
    }

    #[test]
    fn package_folders() {
        let programs = std::env::var("ProgramFiles").unwrap();
        let folder = "Some.App_1.2.3.4_x64__8wekyb3d8bbwe";
        let found = package_of(&format!(r"{programs}\windowsapps\{folder}\bin\a.exe"));
        // There is no such package, so it is not signed either.
        assert_eq!(found, Some(("Some.App_8wekyb3d8bbwe".into(), false)));
        for path in [
            format!(r"C:\Users\WindowsApps\{folder}\a.exe"),
            format!(r"{programs}\WindowsApps\Mutable\{folder}\a.exe"),
            format!(r"{programs}\WindowsApps\{folder}"),
            format!(r"{programs}\WindowsApps2\{folder}\a.exe"),
            format!(r"{programs}\WindowsApps\a.exe"),
        ] {
            assert_eq!(package_of(&path), None, "{path}");
        }
        for folder in ["", "a", "a_1_x64_8wekyb3d8bbwe", "_1_x64__8wekyb3d8bbwe"] {
            assert_eq!(family(folder), None, "{folder}");
        }
    }

    #[test]
    fn version_numbers() {
        let block = |file: [u32; 2], product: u32| {
            let mut b = vec![0u8; 92];
            b[0] = 92;
            for (at, v) in [
                (40, 0xFEEF_04BD),
                (48, file[0]),
                (52, file[1]),
                (56, product),
            ] {
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            }
            b
        };
        let own = block([1 << 16 | 2, 3 << 16 | 4], 10 << 16);
        assert_eq!(version(&own), "1.2.3.4");
        assert_eq!(version(&block([6 << 16 | 2, 5], 10 << 16)), "10.0.0.5");
        assert_eq!(version(&block([6 << 16 | 2, 5], 6 << 16 | 2)), "6.2.0.5");
        assert_eq!(version(&block([0, 0], 10 << 16)), "");
        for n in 0..own.len() {
            let _ = version(&own[..n]);
        }
    }

    /// In a process of its own: other tests here open handles too, and count them.
    #[test]
    fn keeps_no_handles() {
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "facts::tests::child_handles", "--ignored"])
            .creation_flags(CREATE_NO_WINDOW.0)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
    }

    #[test]
    #[ignore = "run in a child process by keeps_no_handles"]
    fn child_handles() {
        let handles = || {
            let mut n = 0;
            // SAFETY: only writes the number.
            unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
            i64::from(n)
        };
        let t = Temp::new("handles", &signed_file());
        let files = [windows_file(r"System32\cmd.exe"), t.path().to_string()];
        files.iter().for_each(|f| drop(read(f)));
        let before = handles();
        for _ in 0..50 {
            files.iter().for_each(|f| drop(read(f)));
        }
        let grew = handles() - before;
        // Windows may keep a few for itself. A leak is 50 or more.
        assert!(grew < 10, "{grew} handles are left open");
    }

    /// Reads the files listed in the text file `TC_LIST` as the recorder does, and prints numbers only.
    #[test]
    #[ignore = "measures: run with --release"]
    fn time_of_listed_files() {
        let list = std::fs::read_to_string(std::env::var("TC_LIST").unwrap()).unwrap();
        // SAFETY: a pseudo-handle of this thread, whose priority is its own.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.unwrap();
        let mut found: BTreeMap<String, (u32, u64, u128)> = BTreeMap::new();
        for path in list.lines() {
            let start = Instant::now();
            let f = read(path);
            let of = match (f.package.as_str(), f.signer.as_str()) {
                ("", "") => "",
                ("", _) => ", with a signer",
                (_, "") => ", in a package",
                _ => ", in a package, with a signer",
            };
            let n = found.entry(format!("{:?}{of}", f.sign)).or_default();
            *n = (n.0 + 1, n.1 + f.size, n.2 + start.elapsed().as_millis());
        }
        for (what, (count, bytes, ms)) in found {
            println!("{count:5} {what}: {} MB in {ms} ms", bytes / 1_000_000);
        }
    }
}
