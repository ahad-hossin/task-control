//! Single copy, show event, elevation, privilege. T10.
//!
//! We run elevated for months, and every program running as the signed-in user is treated as hostile.
//! So: the data folder is opened once and judged through that one handle, the handle stays open so the
//! folder cannot be swapped afterwards, and the elevated side never waits on or sets a named event
//! unless the event carries exactly the access rules we create it with.

use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{addr_of, null_mut};
use std::time::{Duration, Instant};

use windows::core::{w, Owned, Result, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    GetLastError, LocalFree, SetLastError, ERROR_ALREADY_EXISTS, ERROR_CANCELLED,
    ERROR_NOT_ALL_ASSIGNED, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, HANDLE, HLOCAL, LUID,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
};
use windows::Win32::Security::{
    AclSizeInformation, AdjustTokenPrivileges, GetAce, GetAclInformation,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    GetTokenInformation, IsWellKnownSid, LookupAccountSidW, LookupPrivilegeValueW,
    SetKernelObjectSecurity, TokenElevation, TokenElevationType, TokenElevationTypeLimited,
    TokenUser, WinAuthenticatedUserSid, WinBuiltinAdministratorsSid, WinBuiltinUsersSid,
    WinLocalSystemSid, WinMediumLabelSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SE_DACL_PROTECTED,
    SE_DEBUG_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ACCESS_MASK, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_INFORMATION_CLASS, TOKEN_PRIVILEGES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FileAttributeTagInfo, GetDriveTypeW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GETFINALPATHNAMEBYHANDLE_FLAGS, OPEN_ALWAYS, OPEN_EXISTING, READ_CONTROL, VOLUME_NAME_DOS,
    VOLUME_NAME_GUID, WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_ACCESS_RIGHTS,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::setup::{self, name};
use crate::system::locks;

/// The data folder unless the user has chosen another: see `place`. Fixed, not read from the environment: an elevated copy
/// started from a normal one gets that program's environment.
pub const DATA_DIR: &str = name!(r"C:\ProgramData\Task Control", "");
pub(crate) const SHOW_EVENT: &str = name!(r"Local\TaskControl.Show", "");

/// Administrators and SYSTEM only, owned by Administrators, nothing inherited from ProgramData.
const FOLDER_SDDL: &str = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)";
/// Full access (0x1f0003, written out so the stored rule equals this text) for Administrators and
/// SYSTEM; signed-in users get 0x20002, `EVENT_MODIFY_STATE` and `READ_CONTROL`, and nothing else.
/// They can set the event, and read its owner and rules so a normal start can tell our event from a
/// squatter's. They cannot wait on it or change it. The label lets a medium-integrity copy write.
const EVENT_SDDL: &str =
    "O:BAD:P(A;;0x1f0003;;;BA)(A;;0x1f0003;;;SY)(A;;0x20002;;;AU)S:(ML;;NW;;;ME)";
const EVENT_ALL: u32 = 0x1f0003;
const EVENT_USER: u32 = 0x20002;
/// `ACCESS_ALLOWED_ACE_TYPE` and `SYSTEM_MANDATORY_LABEL_ACE_TYPE`: the two rule types read here.
/// Both are a header, a mask and a SID.
pub(crate) const RULE_ALLOW: u8 = 0;
const RULE_LABEL: u8 = 0x11;
/// `IO_REPARSE_TAG_MOUNT_POINT`, whose feature is not enabled: a junction or a mounted drive.
const MOUNT_POINT: u32 = 0xA000_0003;

/// Held by the one running copy: the lock file and the show event.
pub struct Guard {
    dir: Option<PathBuf>,
    event: Owned<HANDLE>,
    /// The folder handle (opened without delete sharing, so the folder cannot be renamed, deleted
    /// or replaced while we run) and the lock file (opened with no sharing at all).
    _folder: Option<(Owned<HANDLE>, Owned<HANDLE>)>,
    refused: Option<Why>,
}

pub enum Start {
    /// This is the running copy.
    Run(Guard),
    /// Another copy was running and has been asked to show its window.
    Signalled,
    /// Asked Windows for an elevated copy of ourselves. Also returned when the user declines the
    /// admin prompt: either way this copy is done and exits normally.
    Relaunched,
}

/// `dir` is the folder of `Place`. With `make` it is created if it is not there; without, that is a
/// refused folder. Wherever it is, it goes through the same check, so an elevated run only ever writes to a folder that Administrators and SYSTEM alone
/// control. It must be a full path on a local drive (`X:\...`); anything else is a refused folder.
///
/// It may sit under a parent that normal users can write to. That is safe while we run: our open
/// handle stops the folder and every folder above it from being renamed or swapped, and we work with
/// the name from `firm_path`, on which there is no link. A link in the name we were given is held by
/// nothing, and is refused. Before we start, whoever controls the parent chooses what the name
/// means, but it still has to pass the check, so the most they can do is point us at some other
/// existing admin-only folder, where we would create `lock` and the database files.
pub fn start(dir: &Path, make: bool) -> Start {
    if is_elevated() {
        return start_in(dir, make, SHOW_EVENT);
    }
    // The installed copy gets its rights from the scheduled task, without a prompt.
    if signal(SHOW_EVENT) || (std::env::args_os().len() == 1 && setup::start_by_task()) {
        return Start::Signalled;
    }
    let _ = relaunch();
    Start::Relaunched
}

impl Guard {
    /// The checked data folder, or `None` if it was refused (see `Notice::FolderRefused`).
    pub fn data_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Why there is no `data_dir`.
    pub(crate) fn refused(&self) -> Option<Why> {
        self.refused
    }

    /// Auto-reset event that another copy sets to ask for the window.
    pub fn show_event(&self) -> HANDLE {
        *self.event
    }
}

pub fn enable_debug_privilege() -> Result<()> {
    unsafe {
        let token = own_token(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY)?;
        let mut luid = LUID::default();
        LookupPrivilegeValueW(PCWSTR::null(), SE_DEBUG_NAME, &mut luid)?;
        let state = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        AdjustTokenPrivileges(*token, false, Some(&state), 0, None, None)?;
        // Success with this error means the token does not hold the privilege.
        let e = GetLastError();
        if e == ERROR_NOT_ALL_ASSIGNED {
            return Err(e.into());
        }
        Ok(())
    }
}

/// The elevated start, with the folder and event name as parameters so tests stay out of ProgramData.
fn start_in(dir: &Path, make: bool, event_name: &str) -> Start {
    let give_up = Instant::now() + Duration::from_secs(2);
    let mut refused = None;
    let folder = loop {
        match claim(dir, make) {
            Folder::Held(dir, folder, lock) => break Some((dir, (folder, lock))),
            // At the start of Windows another drive may come a moment later than we do.
            Folder::Refused(Why::Open) if !make && Instant::now() < give_up => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Folder::Refused(why) => {
                eprintln!(
                    "data folder {} refused ({why:?}): running without recording",
                    dir.display()
                );
                if let Some(link) = link_in(dir) {
                    eprintln!("{} is a link to another place", link.display());
                }
                refused = Some(why);
                break None;
            }
            // Usually a running copy, which we signal. With no event of ours to signal it may be
            // antivirus or a backup tool holding the lock file for a moment, so try again for a
            // while. A copy that never gets an event of ours (name taken) still ends up here.
            Folder::Busy => {
                if signal(event_name) || Instant::now() >= give_up {
                    return Start::Signalled;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    // Without the lock (folder refused), the event alone decides whether a copy is running.
    let Some(event) = show_event(event_name) else {
        return Start::Signalled;
    };
    let (dir, folder) = folder.unzip();
    Start::Run(Guard {
        dir,
        event,
        _folder: folder,
        refused,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// Not a full path on a local fixed drive.
    Path,
    /// Could not be created or opened.
    Open,
    /// A junction, symlink or other reparse point, or below one: see `link_in`.
    Link,
    NotFolder,
    /// Not owned by Administrators or SYSTEM.
    Owner,
    /// A rule for anyone but Administrators and SYSTEM, a rule that is not a plain allow, or no list.
    Rule,
    /// Rules can still flow in from the parent folder.
    Inherits,
    /// The lock file could not be opened, for a reason other than a running copy.
    Lock,
}

pub(crate) enum Folder {
    /// The folder's `firm_path`, and the handles of the folder and of the lock file: nobody else can
    /// use it while they are open.
    Held(PathBuf, Owned<HANDLE>, Owned<HANDLE>),
    /// The lock file is held: a real copy is running.
    Busy,
    Refused(Why),
}

/// Creates (only with `make`) or opens the folder once, judges that handle, then takes the lock
/// file. Nothing is repaired: a folder we did not make correctly is refused.
pub(crate) fn claim(dir: &Path, make: bool) -> Folder {
    let folder = if make { private_folder(dir) } else { ours(dir) };
    let folder = match folder {
        Ok(h) => h,
        Err(why) => return Folder::Refused(why),
    };
    let Some(dir) = firm_path(*folder) else {
        return Folder::Refused(Why::Open);
    };
    // By path, which is safe now: `folder` pins the name, and only Administrators and SYSTEM can
    // write inside. The reparse flag means a link named `lock` is opened itself, never followed.
    let lock = wide(dir.join("lock"));
    let opened = unsafe {
        CreateFileW(
            PCWSTR(lock.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    };
    match opened {
        Ok(h) => Folder::Held(dir, folder, unsafe { Owned::new(h) }),
        Err(e) if e.code() == ERROR_SHARING_VIOLATION.to_hresult() => Folder::Busy,
        Err(_) => Folder::Refused(Why::Lock),
    }
}

/// `X:\...` only: no UNC, device or relative path, no `..`, no stream name.
pub(crate) fn local_path(dir: &Path) -> bool {
    let mut parts = dir.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && parts.next() == Some(Component::RootDir)
        && parts.all(|c| matches!(c, Component::Normal(n) if !n.to_string_lossy().contains(':')))
}

fn final_path(h: HANDLE, name: GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<Vec<u16>> {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetFinalPathNameByHandleW(h, &mut buf, name) } as usize;
    let path = buf.get(..len).filter(|p| !p.is_empty())?;
    Some(path.into())
}

/// Where the open handle of a local folder really is, with every link on the way followed, in full
/// names and as they are written: `X:\...`.
pub(crate) fn real_path(h: HANDLE) -> Option<PathBuf> {
    let path = final_path(h, VOLUME_NAME_DOS)?;
    Some(OsString::from_wide(path.strip_prefix(&[92, 92, 63, 92])?).into())
}

/// The name to work with as long as `h` is open. Nothing on it can be made to point elsewhere: it has
/// no links, and the open handle keeps every folder on it. A drive that has no letter, only a folder
/// it is mounted in, is named by its ID, since that folder can be pointed at another place.
pub(crate) fn firm_path(h: HANDLE) -> Option<PathBuf> {
    let dos = final_path(h, VOLUME_NAME_DOS)?;
    // `\\?\X:` and `\\?\Volume{...}`: below its letter a drive has the same names as below its ID.
    match final_path(h, VOLUME_NAME_GUID) {
        Some(id) if id.get(48..) != dos.get(6..) => Some(OsString::from_wide(&id).into()),
        _ => real_path(h),
    }
}

/// The first link in `dir`, from the drive down: a folder that is really somewhere else. A folder in
/// which a drive is mounted is none.
pub(crate) fn link_in(dir: &Path) -> Option<PathBuf> {
    let mut all: Vec<_> = dir.ancestors().collect();
    all.reverse();
    all.into_iter().find(|p| is_link(p)).map(Into::into)
}

fn is_link(path: &Path) -> bool {
    let drive = |to: PathBuf| {
        let to = to.to_string_lossy();
        to.starts_with(r"\\?\Volume{") && to.ends_with(r"}\")
    };
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())
        && !std::fs::read_link(path).is_ok_and(drive)
}

/// Where the open handle really is must be `\\?\X:\...` on a fixed drive. This follows any links
/// in the folders above, and a drive letter can itself be pointed at a network share, whose server
/// could report any owner and rules it likes.
fn on_fixed_drive(h: HANDLE) -> bool {
    let buf = final_path(h, VOLUME_NAME_DOS).unwrap_or_default();
    let ok =
        buf.len() >= 7 && buf[..4] == [92, 92, 63, 92] && buf[5] == b':' as u16 && buf[6] == 92;
    // DRIVE_FIXED
    ok && unsafe { GetDriveTypeW(PCWSTR([buf[4], buf[5], 92, 0].as_ptr())) } == 3
}

/// Opens or creates a folder that only Administrators and SYSTEM can use. One that was there with
/// other rights is refused.
pub(crate) fn private_folder(dir: &Path) -> std::result::Result<Owned<HANDLE>, Why> {
    judged(open_folder(dir, FOLDER_SDDL)?.0)
}

/// The same for a folder that has to be there.
pub(crate) fn ours(dir: &Path) -> std::result::Result<Owned<HANDLE>, Why> {
    judged(hold(dir)?)
}

fn judged(folder: Owned<HANDLE>) -> std::result::Result<Owned<HANDLE>, Why> {
    folder_ok(&describe_handle(*folder, SE_FILE_OBJECT).ok_or(Why::Open)?)?;
    Ok(folder)
}

/// Opens the folder, or creates it with the rights `sddl` (true: it is new). The rights of a folder
/// that was there are for the caller to judge, on the handle. While that is open, the folder and
/// those above it cannot be renamed or deleted.
pub(crate) fn open_folder(
    dir: &Path,
    sddl: &str,
) -> std::result::Result<(Owned<HANDLE>, bool), Why> {
    if !local_path(dir) {
        return Err(Why::Path);
    }
    let path = wide(dir);
    let sd = Sd::parse(sddl).ok_or(Why::Open)?;
    unsafe {
        let new = match CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&sd.attributes())) {
            Ok(()) => true,
            Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => false,
            Err(_) => return Err(Why::Open),
        };
        // Whether or not we just created it, judge what this handle opened, never the path again.
        hold(dir).map(|h| (h, new))
    }
}

/// The same name, apart from letter case and `\\?\`.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    lower(a) == lower(b)
}

pub(crate) fn lower(p: &Path) -> PathBuf {
    let p = p.to_string_lossy().to_lowercase();
    PathBuf::from(p.strip_prefix(r"\\?\").unwrap_or(&p))
}

/// Opens a folder that is there. It is no link, not below one, and on a fixed drive; its rights are
/// not judged. Work in it with its `firm_path`: `dir` can be written in a way that nothing holds.
pub(crate) fn hold(dir: &Path) -> std::result::Result<Owned<HANDLE>, Why> {
    if !local_path(dir) {
        return Err(Why::Path);
    }
    let path = wide(dir);
    // SAFETY: `path` ends with NUL, and the size is that of `tag`.
    unsafe {
        // No delete sharing: from here on nobody can rename or delete the folder or one above it.
        let open = |flags| {
            let h = CreateFileW(
                PCWSTR(path.as_ptr()),
                // With less than the right to list it, Windows does not look at the sharing below.
                (READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | flags,
                None,
            );
            let h = Owned::new(h.map_err(|_| Why::Open)?);
            let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
            GetFileInformationByHandleEx(
                *h,
                FileAttributeTagInfo,
                &mut tag as *mut _ as *mut c_void,
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
            .map_err(|_| Why::Open)?;
            Ok((h, tag))
        };
        // The reparse flag opens a link itself instead of following it.
        let (mut h, mut tag) = open(FILE_FLAG_OPEN_REPARSE_POINT)?;
        if tag.ReparseTag == MOUNT_POINT && !is_link(dir) {
            (h, tag) = open(FILE_FLAGS_AND_ATTRIBUTES(0))?; // the drive that is mounted there
        }
        if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(Why::Link);
        }
        if tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
            return Err(Why::NotFolder);
        }
        if !on_fixed_drive(*h) {
            return Err(Why::Path);
        }
        // Another name for the same place is fine: letter case, a short name, a letter of `subst`.
        let real = real_path(*h).ok_or(Why::Open)?;
        if !same_path(&real, dir) && link_in(dir).is_some() {
            return Err(Why::Link);
        }
        Ok(h)
    }
}

/// Gives a folder of ours, and everything in it, the rights again that `private_folder` gives. For
/// one that others were let into (`Why::Rule`, `Why::Inherits`), and for no other.
///
/// Until the last step the folder has a rule that `claim` refuses, so what ends in between leaves a
/// folder that is not used. `clean` runs before that step, when nobody else can change anything in
/// the folder any more; its error is one of the repair.
///
/// What another program has open keeps the rights it was opened with, also the one to change the
/// rights. So the folder is not taken as long as anybody has something in it open.
pub(crate) fn repair(dir: &Path, clean: &dyn Fn() -> Repaired) -> Repaired {
    let trusted = |who| matches!(who, Who::Admins | Who::System);
    repair_as(dir, FOLDER_SDDL, trusted, clean)
}

type Repaired = std::result::Result<(), String>;

fn repair_as(
    dir: &Path,
    sddl: &str,
    trusted: fn(Who) -> bool,
    clean: &dyn Fn() -> Repaired,
) -> Repaired {
    let folder = open_alone(dir)?;
    let owner = describe_handle(*folder.0, SE_FILE_OBJECT).map(|d| d.owner);
    if !folder.1 || !owner.is_some_and(trusted) || hold(dir).is_err() {
        return Err(tf!(
            "{folder} is not a folder of Task Control.",
            folder = dir.display()
        ));
    }
    // Before anything is changed.
    each(dir, &|_, _| Ok(()))?;
    give(*folder.0, &format!("{sddl}(A;;RC;;;BU)"), dir)?;
    let file = sddl.replace("OICI", "");
    each(dir, &|(h, is_dir), path| {
        give(**h, if *is_dir { sddl } else { &file }, path)
    })?;
    // Nobody can open anything any more, so who has nothing open now stays out.
    each(dir, &|(h, _), path| only_we_use(**h, path))?;
    only_we_use(*folder.0, dir)?;
    clean()?;
    give(*folder.0, sddl, dir)
}

/// A file or folder, and whether it is a folder.
type Opened = (Owned<HANDLE>, bool);

/// Opens a file or folder to change its rights. Fails while another program has it open to write,
/// which would go on whatever the rights are, and for a link of either kind: what is changed there
/// would be changed somewhere else.
fn open_alone(path: &Path) -> std::result::Result<Opened, String> {
    let name = wide(path);
    let give_up = Instant::now() + Duration::from_secs(2);
    let access = READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_GENERIC_READ;
    // SAFETY: `name` ends with NUL, and `info` outlives the call.
    unsafe {
        let h = loop {
            let opened = CreateFileW(
                PCWSTR(name.as_ptr()),
                access.0,
                FILE_SHARE_READ,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            );
            match opened {
                Ok(h) => break Owned::new(h),
                // An antivirus program holds it for a moment.
                Err(e) if e.code() == ERROR_SHARING_VIOLATION.to_hresult() => {
                    if Instant::now() >= give_up {
                        return Err(in_use(path));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    let why = setup::plain(e);
                    return Err(tf!(
                        "{path} could not be opened. {why}",
                        path = path.display(),
                        why = why
                    ));
                }
            }
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        GetFileInformationByHandle(*h, &mut info).map_err(setup::plain)?;
        let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let link = info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
        if link || (!is_dir && info.nNumberOfLinks > 1) {
            return Err(tf!(
                "{path} is a link to another place. Delete it and try again.",
                path = path.display()
            ));
        }
        Ok((h, is_dir))
    }
}

/// Runs `job` for everything in `dir`, at any depth, a folder before what is in it.
fn each(
    dir: &Path,
    job: &dyn Fn(&Opened, &Path) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    let failed = |e| {
        tf!(
            "{path} could not be read. {why}",
            path = dir.display(),
            why = e
        )
    };
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        let opened = open_alone(&path)?;
        job(&opened, &path)?;
        if opened.1 {
            each(&path, job)?;
        }
    }
    Ok(())
}

/// Sharing does not tell of a program that opened it only to change its rights; this does.
fn only_we_use(h: HANDLE, path: &Path) -> Repaired {
    let give_up = Instant::now() + Duration::from_secs(2);
    loop {
        let users = locks::users(h).map_err(setup::plain)?;
        if users.iter().all(|pid| *pid == std::process::id()) {
            return Ok(());
        }
        if Instant::now() >= give_up {
            return Err(in_use(path));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn in_use(path: &Path) -> String {
    tf!(
        "Another program is using {path}. Close it and try again.",
        path = path.display()
    )
}

/// Sets owner and rules to exactly those of `sddl`.
fn give(h: HANDLE, sddl: &str, path: &Path) -> std::result::Result<(), String> {
    let failed = |why| {
        tf!(
            "The rights of {path} could not be set. {why}",
            path = path.display(),
            why = why
        )
    };
    let sd = Sd::parse(sddl).ok_or_else(|| failed(String::new()))?;
    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // SAFETY: both are valid for the call.
    unsafe { SetKernelObjectSecurity(h, what, sd.0) }.map_err(|e| failed(setup::plain(e)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    Admins,
    System,
    AuthUsers,
    Users,
    MediumLabel,
    Other,
}

/// What we need to know from a security descriptor.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Desc {
    pub owner: Who,
    /// The access list takes nothing from the parent.
    pub protected: bool,
    /// (rule type, mask, who) per rule. `None` means no access list, which allows everyone.
    /// Rule types other than allow and label are reported with mask 0 and `Who::Other`.
    pub rules: Option<Vec<(u8, u32, Who)>>,
}

/// Only Administrators and SYSTEM may own the folder or have any access to it, reading included:
/// the history says what was used and when.
fn folder_ok(d: &Desc) -> std::result::Result<(), Why> {
    let trusted = |who| matches!(who, Who::Admins | Who::System);
    if !trusted(d.owner) {
        return Err(Why::Owner);
    }
    let rules = d.rules.as_ref().ok_or(Why::Rule)?;
    if !rules
        .iter()
        .all(|&(kind, _, who)| kind == RULE_ALLOW && trusted(who))
    {
        return Err(Why::Rule);
    }
    if !d.protected {
        return Err(Why::Inherits);
    }
    Ok(())
}

/// True only for an event with exactly the owner and rules of `EVENT_SDDL`, which a
/// normal-privilege program cannot produce. Anything else under our name is somebody else's object
/// (or a link to one): the elevated side must neither wait on it nor set it, and a normal start must
/// not take it for a running copy.
fn event_is_ours(d: &Desc) -> bool {
    d.owner == Who::Admins
        && d.rules.as_deref()
            == Some(&[
                (RULE_ALLOW, EVENT_ALL, Who::Admins),
                (RULE_ALLOW, EVENT_ALL, Who::System),
                (RULE_ALLOW, EVENT_USER, Who::AuthUsers),
            ])
}

/// The event to wait on, or `None` if an elevated copy already owns the name and has been signalled.
fn show_event(name: &str) -> Option<Owned<HANDLE>> {
    let name = wide(name);
    unsafe {
        let named = Sd::parse(EVENT_SDDL).and_then(|sd| {
            // The folder calls above leave this same error code behind.
            SetLastError(ERROR_SUCCESS);
            let h = CreateEventW(Some(&sd.attributes()), false, false, PCWSTR(name.as_ptr()));
            let existed = GetLastError() == ERROR_ALREADY_EXISTS;
            h.ok().map(|h| (Owned::new(h), existed))
        });
        match named {
            Some((h, false)) => return Some(h),
            Some((h, true))
                if describe_handle(*h, SE_KERNEL_OBJECT).is_some_and(|d| event_is_ours(&d)) =>
            {
                let _ = SetEvent(*h);
                return None;
            }
            _ => {}
        }
        // Another program holds the name. Its object could be signalled forever or point anywhere,
        // so wait on a private event instead. The tray icon and hotkey still open the window.
        eprintln!(
            "show event name is taken by another program: a second start cannot show the window"
        );
        let h = CreateEventW(None, false, false, PCWSTR::null()).expect("create private event");
        Some(Owned::new(h))
    }
}

/// Sets the named show event, but only if it is exactly ours. A missing, foreign or unreadable
/// event gives false: the elevated side cannot be steered into setting some other program's event,
/// and a squatter cannot make a normal start exit as if a copy were running.
pub(crate) fn signal(name: &str) -> bool {
    // SAFETY: the handle is open.
    our_event(name, EVENT_MODIFY_STATE).is_some_and(|h| unsafe { SetEvent(*h) }.is_ok())
}

/// A copy with this show event is running: asked as in `signal`, without showing its window.
pub fn running(name: &str) -> bool {
    our_event(name, SYNCHRONIZATION_ACCESS_RIGHTS(0)).is_some()
}

/// The event with this name, opened with `access`, if it is exactly ours.
fn our_event(name: &str, access: SYNCHRONIZATION_ACCESS_RIGHTS) -> Option<Owned<HANDLE>> {
    let name = wide(name);
    let access = access | SYNCHRONIZATION_ACCESS_RIGHTS(READ_CONTROL.0);
    // SAFETY: `name` ends in a NUL; the handle is closed once.
    let h = unsafe { Owned::new(OpenEventW(access, false, PCWSTR(name.as_ptr())).ok()?) };
    describe_handle(*h, SE_KERNEL_OBJECT)
        .is_some_and(|d| event_is_ours(&d))
        .then_some(h)
}

/// Asks Windows to start us elevated with the same arguments, and returns that process. `None`
/// means there is none. Declining the prompt is not an error.
pub(crate) fn relaunch() -> Option<Owned<HANDLE>> {
    relaunch_with(std::env::args_os().skip(1))
}

/// The same with other arguments.
pub(crate) fn relaunch_with(args: impl IntoIterator<Item = OsString>) -> Option<Owned<HANDLE>> {
    if cfg!(test) {
        panic!("a test must not ask for administrator rights");
    }
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("cannot find our own path to start elevated");
        return None;
    };
    let exe = wide(exe);
    let args = join_args(args);
    unsafe {
        let mut run = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        if let Err(e) = ShellExecuteExW(&mut run) {
            if e.code() != ERROR_CANCELLED.to_hresult() {
                eprintln!("could not start elevated: {e:?}");
            }
            return None;
        }
        (!run.hProcess.is_invalid()).then(|| Owned::new(run.hProcess))
    }
}

/// One command line from arguments, NUL-terminated, quoted so `CommandLineToArgvW` gives them back.
pub(crate) fn join_args(args: impl IntoIterator<Item = OsString>) -> Vec<u16> {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    let mut out = Vec::new();
    for arg in args {
        if !out.is_empty() {
            out.push(b' ' as u16);
        }
        let arg: Vec<u16> = arg.encode_wide().collect();
        let plain = !arg.is_empty() && !arg.iter().any(|&c| c == QUOTE || c <= b' ' as u16);
        if plain {
            out.extend(arg);
            continue;
        }
        out.push(QUOTE);
        let mut slashes = 0;
        for c in arg {
            if c == SLASH {
                slashes += 1;
            } else {
                if c == QUOTE {
                    // Backslashes before a quote are doubled, plus one to escape the quote.
                    out.extend(std::iter::repeat_n(SLASH, slashes + 1));
                }
                slashes = 0;
            }
            out.push(c);
        }
        // Trailing backslashes are doubled so they do not escape the closing quote.
        out.extend(std::iter::repeat_n(SLASH, slashes));
        out.push(QUOTE);
    }
    out.push(0);
    out
}

pub(crate) fn is_elevated() -> bool {
    // SAFETY: the pseudo handle of this process is always valid.
    process_elevated(unsafe { GetCurrentProcess() })
}

/// `process` needs `PROCESS_QUERY_LIMITED_INFORMATION`. False if Windows does not say.
pub(crate) fn process_elevated(process: HANDLE) -> bool {
    token(process, TOKEN_QUERY)
        .and_then(|t| token_value::<TOKEN_ELEVATION>(&t, TokenElevation))
        .is_ok_and(|e| e.TokenIsElevated != 0)
}

/// This user is an administrator, and this process has only the normal half of the rights.
pub(crate) fn can_elevate() -> bool {
    own_token(TOKEN_QUERY)
        .and_then(|t| token_value::<TOKEN_ELEVATION_TYPE>(&t, TokenElevationType))
        .is_ok_and(|t| t == TokenElevationTypeLimited)
}

/// The SID of the user this process runs as, as text.
pub(crate) fn user_sid() -> Result<String> {
    // SAFETY: the pseudo handle of this process is always valid.
    process_sid(unsafe { GetCurrentProcess() })
}

/// The same for another process, which needs `PROCESS_QUERY_LIMITED_INFORMATION`.
pub(crate) fn process_sid(process: HANDLE) -> Result<String> {
    let mut text = PWSTR::null();
    let token = token(process, TOKEN_QUERY)?;
    // SAFETY: `text` is freed once.
    unsafe {
        with_user(&token, |sid| ConvertSidToStringSidW(sid, &mut text))?;
        let sid = String::from_utf16_lossy(text.as_wide());
        LocalFree(Some(HLOCAL(text.0 as _)));
        Ok(sid)
    }
}

/// Domain (or PC) and name of the user this process runs as.
pub(crate) fn user_name() -> Result<(String, String)> {
    let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut n, mut d) = (name.len() as u32, domain.len() as u32);
    let (to_name, to_domain) = (PWSTR(name.as_mut_ptr()), PWSTR(domain.as_mut_ptr()));
    let mut kind = Default::default();
    // SAFETY: `n` and `d` are the sizes of the buffers.
    with_user(&*own_token(TOKEN_QUERY)?, |sid| unsafe {
        LookupAccountSidW(
            None,
            sid,
            Some(to_name),
            &mut n,
            Some(to_domain),
            &mut d,
            &mut kind,
        )
    })?;
    let text = |b: &[u16], len: u32| String::from_utf16_lossy(&b[..len as usize]);
    Ok((text(&domain, d), text(&name, n)))
}

fn with_user(token: &HANDLE, f: impl FnOnce(PSID) -> Result<()>) -> Result<()> {
    // Room for the structure and the SID it points to, which lies behind it: never moved.
    let mut buf = [0u64; 16];
    let (size, mut len) = (size_of_val(&buf) as u32, 0);
    // SAFETY: the sizes are those of `buf`, which is aligned for the structure.
    unsafe {
        let to = Some(buf.as_mut_ptr() as *mut c_void);
        GetTokenInformation(*token, TokenUser, to, size, &mut len)?;
        f((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid)
    }
}

pub(crate) fn own_token(access: TOKEN_ACCESS_MASK) -> Result<Owned<HANDLE>> {
    token(unsafe { GetCurrentProcess() }, access)
}

fn token(process: HANDLE, access: TOKEN_ACCESS_MASK) -> Result<Owned<HANDLE>> {
    let mut h = HANDLE::default();
    unsafe {
        OpenProcessToken(process, access, &mut h)?;
        Ok(Owned::new(h))
    }
}

/// `T` must be plain numbers, as large as what Windows returns for `class` or larger.
pub(crate) fn token_value<T: Copy>(token: &HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    let mut len = 0;
    unsafe {
        let to = Some(value.as_mut_ptr() as *mut c_void);
        GetTokenInformation(*token, class, to, size_of::<T>() as u32, &mut len)?;
        Ok(value.assume_init())
    }
}

pub(crate) fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// A security descriptor allocated by Windows.
pub(crate) struct Sd(PSECURITY_DESCRIPTOR);

impl Sd {
    pub fn parse(sddl: &str) -> Option<Sd> {
        let text = wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(text.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .ok()?;
        }
        Some(Sd(sd))
    }

    /// Valid only while `self` lives.
    pub fn get(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    /// Valid only while `self` lives.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0 .0,
            bInheritHandle: false.into(),
        }
    }

    pub fn describe(&self) -> Option<Desc> {
        // SAFETY: Windows made the descriptor, and it lives as long as `self`.
        unsafe { describe(self.0) }
    }
}

impl Drop for Sd {
    fn drop(&mut self) {
        unsafe {
            LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

/// Owner and access rules of the object behind an open handle.
pub(crate) fn describe_handle(h: HANDLE, kind: SE_OBJECT_TYPE) -> Option<Desc> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        if GetSecurityInfo(h, kind, info, None, None, None, None, Some(&mut sd)) != ERROR_SUCCESS {
            return None;
        }
        Sd(sd).describe()
    }
}

/// `sd` must be a valid security descriptor.
unsafe fn describe(sd: PSECURITY_DESCRIPTOR) -> Option<Desc> {
    let mut owner = PSID::default();
    let mut defaulted = BOOL::default();
    GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted).ok()?;
    let (mut control, mut revision) = (0u16, 0u32);
    GetSecurityDescriptorControl(sd, &mut control, &mut revision).ok()?;
    let mut present = BOOL::default();
    let mut acl: *mut ACL = null_mut();
    GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted).ok()?;
    let rules = if present.as_bool() && !acl.is_null() {
        Some(acl_rules(acl)?)
    } else {
        None
    };
    Some(Desc {
        owner: who(owner),
        protected: control & SE_DACL_PROTECTED.0 != 0,
        rules,
    })
}

/// `acl` must be a valid access list.
unsafe fn acl_rules(acl: *const ACL) -> Option<Vec<(u8, u32, Who)>> {
    let mut size = ACL_SIZE_INFORMATION::default();
    GetAclInformation(
        acl,
        &mut size as *mut _ as *mut c_void,
        size_of::<ACL_SIZE_INFORMATION>() as u32,
        AclSizeInformation,
    )
    .ok()?;
    let mut rules = Vec::new();
    for i in 0..size.AceCount {
        let mut ace: *mut c_void = null_mut();
        GetAce(acl, i, &mut ace).ok()?;
        let kind = (*(ace as *const ACE_HEADER)).AceType;
        rules.push(if kind == RULE_ALLOW || kind == RULE_LABEL {
            let ace = ace as *const ACCESS_ALLOWED_ACE;
            let sid = PSID(addr_of!((*ace).SidStart) as *mut c_void);
            (kind, (*ace).Mask, who(sid))
        } else {
            (kind, 0, Who::Other)
        });
    }
    Some(rules)
}

/// `sid` must be null or a valid SID.
unsafe fn who(sid: PSID) -> Who {
    if sid.0.is_null() {
        return Who::Other;
    }
    for (kind, who) in [
        (WinBuiltinAdministratorsSid, Who::Admins),
        (WinLocalSystemSid, Who::System),
        (WinAuthenticatedUserSid, Who::AuthUsers),
        (WinBuiltinUsersSid, Who::Users),
        (WinMediumLabelSid, Who::MediumLabel),
    ] {
        if IsWellKnownSid(sid, kind).as_bool() {
            return who;
        }
    }
    Who::Other
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    use windows::Win32::Foundation::{E_ACCESSDENIED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Security::GetSecurityDescriptorSacl;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, PROCESS_CREATION_FLAGS,
        SYNCHRONIZATION_SYNCHRONIZE,
    };
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    pub(crate) const CHILD_VAR: &str = "TASKCONTROL_SINGLE_TEST_CHILD";

    fn desc(sddl: &str) -> Desc {
        let sd = Sd::parse(sddl).unwrap_or_else(|| panic!("{sddl} does not convert"));
        sd.describe().unwrap()
    }

    /// A path in the temp folder that does not exist yet.
    fn temp(name: &str) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("taskcontrol-single-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    /// As `firm_path` gives it: the temp folder of a GitHub runner is given as a short name.
    pub(crate) fn full(dir: &Path) -> PathBuf {
        let full = fs::canonicalize(dir).unwrap();
        full.to_str().unwrap().replace(r"\\?\", "").into()
    }

    fn event_name(name: &str) -> String {
        format!(r"Local\TaskControl.Test.{}.{name}", std::process::id())
    }

    fn signalled(h: HANDLE, ms: u32) -> bool {
        match unsafe { WaitForSingleObject(h, ms) } {
            WAIT_OBJECT_0 => true,
            WAIT_TIMEOUT => false,
            other => panic!("wait failed: {other:?}"),
        }
    }

    #[test]
    fn descriptors_convert_with_expected_rights() {
        let all = 0x1f01ff; // FILE_ALL_ACCESS
        let folder = desc(FOLDER_SDDL);
        assert_eq!(
            folder,
            Desc {
                owner: Who::Admins,
                protected: true,
                rules: Some(vec![
                    (RULE_ALLOW, all, Who::Admins),
                    (RULE_ALLOW, all, Who::System)
                ]),
            }
        );
        assert_eq!(folder_ok(&folder), Ok(()));

        let event = desc(EVENT_SDDL);
        assert!(event.protected);
        assert!(event_is_ours(&event));
        // Signed-in users can set the event and do nothing else.
        assert_eq!(
            event.rules.unwrap()[2],
            (
                RULE_ALLOW,
                EVENT_MODIFY_STATE.0 | READ_CONTROL.0,
                Who::AuthUsers
            )
        );

        // Medium label, no write up (mask 1).
        let sd = Sd::parse(EVENT_SDDL).unwrap();
        let (mut present, mut defaulted) = (BOOL::default(), BOOL::default());
        let mut sacl: *mut ACL = null_mut();
        unsafe {
            GetSecurityDescriptorSacl(sd.0, &mut present, &mut sacl, &mut defaulted).unwrap();
            assert!(present.as_bool());
            assert_eq!(
                acl_rules(sacl).unwrap(),
                [(RULE_LABEL, 1, Who::MediumLabel)]
            );
        }
    }

    #[test]
    fn event_with_other_owner_or_rights_is_not_ours() {
        // Users may also wait (SYNCHRONIZE).
        assert!(!event_is_ours(&desc(
            "O:BAD:P(A;;0x1f0003;;;BA)(A;;0x1f0003;;;SY)(A;;0x100002;;;AU)"
        )));
        assert!(!event_is_ours(&desc(
            "O:BUD:P(A;;0x1f0003;;;BA)(A;;0x1f0003;;;SY)(A;;0x20002;;;AU)"
        )));
        assert!(!event_is_ours(&desc(
            "O:BAD:P(A;;0x1f0003;;;BA)(A;;0x1f0003;;;SY)(A;;0x20002;;;WD)"
        )));
        assert!(!event_is_ours(&desc(
            "O:BAD:P(A;;0x1f0003;;;BA)(A;;0x1f0003;;;SY)"
        )));
        assert!(!event_is_ours(&desc("O:BA")));
    }

    #[test]
    fn only_full_local_paths() {
        assert!(local_path(Path::new(DATA_DIR)));
        assert!(local_path(Path::new(r"d:\data")));
        for bad in [
            r"\\server\share\data",
            r"\\?\C:\data",
            r"\\.\C:\data",
            r"\\?\UNC\server\share",
            r"C:data",
            r"data",
            r".\data",
            r"\data",
            r"C:\a\..\data",
            r"C:\data:stream",
            r"C:",
            "",
        ] {
            assert!(!local_path(Path::new(bad)), "{bad}");
            assert!(
                matches!(claim(Path::new(bad), true), Folder::Refused(Why::Path)),
                "{bad}"
            );
        }
    }

    #[test]
    fn folder_rules() {
        let me = user_sid().unwrap();
        let ok = |sddl: &str| folder_ok(&desc(sddl));
        assert_eq!(ok("O:SYD:P(A;OICI;FA;;;SY)"), Ok(()));
        // Any access for anyone else, even read-only.
        for other in ["BU", "AU", "WD", "CO", "IU"] {
            let read = format!("O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FR;;;{other})");
            assert_eq!(ok(&read), Err(Why::Rule), "{read}");
            let write = format!("O:BAD:P(A;OICI;FA;;;BA)(A;OICIIO;FA;;;{other})");
            assert_eq!(ok(&write), Err(Why::Rule), "{write}");
        }
        // No access list allows everyone; a deny rule is not something we wrote.
        assert_eq!(ok("O:BA"), Err(Why::Rule));
        assert_eq!(ok("O:BAD:P(D;;FA;;;WD)(A;OICI;FA;;;BA)"), Err(Why::Rule));
        assert_eq!(ok("O:BUD:P(A;OICI;FA;;;BA)"), Err(Why::Owner));
        // Inherited rules: for Users as ProgramData gives them, and for trusted groups only.
        assert_eq!(
            ok("O:BAD:AI(A;OICIID;FA;;;BA)(A;OICIID;0x1301bf;;;BU)"),
            Err(Why::Rule)
        );
        assert_eq!(
            ok("O:BAD:AI(A;OICIID;FA;;;BA)(A;OICIID;FA;;;SY)"),
            Err(Why::Inherits)
        );
        assert_eq!(ok("O:BAD:(A;OICI;FA;;;BA)"), Err(Why::Inherits));
        // The current user, unless the tests run as SYSTEM itself.
        if me != "S-1-5-18" {
            assert_eq!(
                ok(&format!("O:BAD:P(A;OICI;FA;;;BA)(A;;FA;;;{me})")),
                Err(Why::Rule)
            );
            assert_eq!(ok(&format!("O:{me}D:P(A;OICI;FA;;;BA)")), Err(Why::Owner));
        }
    }

    #[test]
    fn ordinary_folder_is_refused() {
        // Unelevated it is owned by the user; elevated it still inherits the temp folder's rules.
        let dir = temp("plain");
        fs::create_dir(&dir).unwrap();
        assert!(matches!(
            claim(&dir, true),
            Folder::Refused(Why::Owner | Why::Rule | Why::Inherits)
        ));
        assert!(!dir.join("lock").exists());
        fs::remove_dir(&dir).unwrap();
    }

    fn junction(link: &Path, target: &Path) {
        let mut c = std::process::Command::new("cmd");
        let made = c.args(["/c", "mklink", "/J"]).args([link, target]).output();
        assert!(made.unwrap().status.success());
    }

    /// The handle would hold the real folder and not the link, which can then lead elsewhere.
    #[test]
    fn a_link_above_the_folder_is_refused_and_named() {
        let top = temp("above");
        let (real, link) = (top.join("real"), top.join("link"));
        fs::create_dir_all(real.join("data")).unwrap();
        junction(&link, &real);
        let dir = link.join("data");
        assert_eq!(hold(&dir).err(), Some(Why::Link));
        assert_eq!(link_in(&dir), Some(link.clone()));
        assert!(matches!(claim(&dir, false), Folder::Refused(Why::Link)));
        fs::remove_dir(&link).unwrap();
        assert!(hold(&real.join("data")).is_ok() && link_in(&real).is_none());
        fs::remove_dir_all(&top).unwrap();
    }

    /// Windows has more than one name for a folder that is no link.
    #[test]
    fn another_name_for_the_same_folder_is_fine() {
        let top = temp("names");
        let dir = top.join("Data");
        fs::create_dir_all(&dir).unwrap();
        let firm = |p: &Path| firm_path(*hold(p).unwrap()).unwrap();
        let real = firm(&dir);
        assert!(real.is_absolute() && real.ends_with("Data"));
        assert_eq!(
            firm(dir.to_string_lossy().to_uppercase()[..].as_ref()),
            real
        );

        // A drive that is mounted in a folder: the same kind of link as a junction.
        let id = final_path(*hold(&dir).unwrap(), VOLUME_NAME_GUID).unwrap();
        let drive = PathBuf::from(OsString::from_wide(&id[..49]));
        let mount = top.join("mount");
        junction(&mount, &drive);
        assert!(link_in(&mount).is_none());
        let below: PathBuf = real.components().skip(2).collect();
        assert_eq!(firm(&mount.join(below)), real);
        assert_eq!(firm(&mount), real.ancestors().last().unwrap());
        fs::remove_dir(&mount).unwrap();
        fs::remove_dir_all(&top).unwrap();

        // Short names are switched off on some drives.
        let short = Path::new(r"C:\PROGRA~1\COMMON~1");
        if short.exists() {
            assert_eq!(firm(short), Path::new(r"C:\Program Files\Common Files"));
        }
    }

    #[test]
    fn junction_and_file_are_refused() {
        let (target, link, file) = (temp("target"), temp("link"), temp("file"));
        fs::create_dir(&target).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(matches!(claim(&link, true), Folder::Refused(Why::Link)));
        assert!(!target.join("lock").exists());
        fs::remove_dir(&link).unwrap();
        fs::remove_dir(&target).unwrap();

        fs::write(&file, b"").unwrap();
        assert!(matches!(
            claim(&file, true),
            Folder::Refused(Why::NotFolder)
        ));
        fs::remove_file(&file).unwrap();
    }

    /// A folder with the rights `sddl`, or `None` when this process may not make it.
    fn made(name: &str, sddl: &str) -> Option<PathBuf> {
        let dir = temp(name);
        open_folder(&dir, sddl).ok().map(|_| dir)
    }

    fn rights(path: &Path) -> Desc {
        let file = open_alone(path).unwrap();
        describe_handle(*file.0, SE_FILE_OBJECT).unwrap()
    }

    /// The steps, with this user in place of the administrators.
    #[test]
    fn repair_sets_the_rights_of_all_and_follows_no_link() {
        let me = user_sid().unwrap();
        let good = format!("O:{me}D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FA;;;{me})");
        // As Explorer leaves it: one rule more, which everything below has taken over.
        let open = format!("{good}(A;OICI;FA;;;BU)");
        let dir = made("repair", &open).unwrap();
        fs::create_dir(dir.join("dumps")).unwrap();
        let files = [dir.join("history.db"), dir.join(r"dumps\a.dmp")];
        for file in &files {
            fs::write(file, "x").unwrap();
        }
        let again = || repair_as(&dir, &good, |_| true, &|| Ok(()));
        let is_open = |path: &Path| {
            let rules = rights(path).rules.unwrap();
            rules.iter().any(|r| r.2 == Who::Users)
        };
        assert!(is_open(&dir) && files.iter().all(|f| is_open(f)));

        // Somebody can still write, a hard link, a junction: nothing is changed.
        let held = fs::OpenOptions::new().write(true).open(&files[1]).unwrap();
        assert!(again().unwrap_err().contains("Another program is using"));
        drop(held);
        let hard = temp("repair-hard");
        fs::hard_link(&files[1], &hard).unwrap();
        assert!(again().unwrap_err().contains("is a link"));
        fs::remove_file(&hard).unwrap();
        let (target, link) = (temp("repair-target"), dir.join(r"dumps\link"));
        fs::create_dir(&target).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output();
        assert!(made.unwrap().status.success());
        assert!(again().unwrap_err().contains("is a link"));
        assert!(is_open(&dir) && files.iter().all(|f| is_open(f)));
        fs::remove_dir(&link).unwrap();
        fs::remove_dir(&target).unwrap();
        // Not ours.
        assert!(repair_as(&dir, &good, |_| false, &|| Ok(())).is_err() && is_open(&dir));

        assert_eq!(again(), Ok(()));
        assert_eq!(rights(&dir), desc(&good));
        assert_eq!(rights(&dir.join("dumps")), desc(&good));
        let file = desc(&good.replace("OICI", ""));
        assert!(files.iter().all(|f| rights(f) == file));
        assert_eq!(fs::read(&files[0]).unwrap(), b"x");

        // What has to be done before it is used fails: it stays one that `claim` refuses.
        let failed = repair_as(&dir, &good, |_| true, &|| Err("No.".into()));
        assert_eq!(failed, Err("No.".into()));
        assert!(is_open(&dir) && !is_open(&files[0]));
        assert_eq!(again(), Ok(()));

        // A program that may still change the rights, although nothing else tells of it.
        for path in [&dir.join("dumps"), &files[0]] {
            let mut other = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "single::tests::keeps_the_right",
                    "--ignored",
                    "--nocapture",
                ])
                .env(CHILD_VAR, path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let said = std::io::BufReader::new(other.stdout.take().unwrap());
            let mut lines = std::io::BufRead::lines(said).map_while(|l| l.ok());
            assert!(lines.any(|l| l.contains("holds it")));
            let said = again().unwrap_err();
            assert!(said.contains(&*path.to_string_lossy()), "{said}");
            assert!(is_open(&dir), "it must not be used");
            drop(other.stdin.take());
            other.wait().unwrap();
        }
        assert_eq!(again(), Ok(()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "helper of the test above, in a process of its own"]
    fn keeps_the_right() {
        let Some(path) = std::env::var_os(CHILD_VAR) else {
            return;
        };
        let (path, all) = (wide(path), FILE_SHARE_READ | FILE_SHARE_WRITE);
        let flags = FILE_FLAG_BACKUP_SEMANTICS;
        // SAFETY: `path` ends with NUL, and the handle is closed once.
        let _held = unsafe {
            let name = PCWSTR(path.as_ptr());
            Owned::new(
                CreateFileW(name, WRITE_DAC.0, all, None, OPEN_EXISTING, flags, None).unwrap(),
            )
        };
        println!("holds it");
        let _ = std::io::stdin().read_line(&mut String::new());
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_repair_makes_the_folder_ours_again() {
        let dir = made("admin-repair", &format!("{FOLDER_SDDL}(A;OICI;FA;;;BU)")).unwrap();
        fs::write(dir.join("history.db"), "kept").unwrap();
        assert!(matches!(claim(&dir, false), Folder::Refused(Why::Rule)));
        repair(&dir, &|| Ok(())).unwrap();
        assert_eq!(rights(&dir), desc(FOLDER_SDDL));
        let file = rights(&dir.join("history.db"));
        assert_eq!(file, desc(&FOLDER_SDDL.replace("OICI", "")));
        assert!(matches!(claim(&dir, false), Folder::Held(..)));
        assert_eq!(fs::read(dir.join("history.db")).unwrap(), b"kept");
        fs::remove_dir_all(&dir).unwrap();
        // Another owner: not ours, whatever its rules are.
        let me = user_sid().unwrap();
        let other = made(
            "admin-other",
            &format!("O:{me}D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;{me})"),
        );
        let other = other.unwrap();
        assert!(repair(&other, &|| Ok(())).is_err());
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn new_folder_needs_elevation() {
        let dir = temp("new");
        match claim(&dir, true) {
            // Elevated (CI): created, restricted, and held.
            Folder::Held(_, folder, _lock) => {
                assert!(is_elevated());
                assert_eq!(
                    describe_handle(*folder, SE_FILE_OBJECT),
                    Some(desc(FOLDER_SDDL))
                );
                assert!(matches!(claim(&dir, true), Folder::Busy));
                assert!(fs::rename(&dir, temp("moved")).is_err());
            }
            // Unelevated: we cannot make Administrators the owner, and nothing is left behind.
            Folder::Refused(Why::Open) => assert!(!is_elevated() && !dir.exists()),
            _ => panic!("unexpected result"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn taken_event_name_is_not_used() {
        let (dir, name) = (temp("taken"), event_name("taken"));
        let wname = wide(&name);
        // Manual reset and signalled: waiting on it would spin forever.
        let theirs =
            unsafe { Owned::new(CreateEventW(None, true, true, PCWSTR(wname.as_ptr())).unwrap()) };
        assert!(!signal(&name) && !running(&name));
        assert!(!running(&event_name("missing")));
        let Start::Run(guard) = start_in(&dir, true, &name) else {
            panic!("expected Run");
        };
        assert_ne!(guard.show_event(), *theirs);
        assert!(!signalled(guard.show_event(), 50));
        assert_eq!(guard.data_dir().is_some(), is_elevated());
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn arguments_survive_quoting() {
        let args = [
            "--data",
            r"C:\Program Files\Task Control\",
            "",
            "plain",
            "two words",
            r#"say "hi""#,
            r"trail\",
            r"trail space\\",
            r#"\\"quoted"\\"#,
            r#"a\"b"#,
            "tab\there",
            "ünï cödé",
            r"\\server\share",
        ];
        let line = join_args(std::iter::once("x").chain(args).map(OsString::from));
        assert_eq!(line.last(), Some(&0));
        let mut n = 0;
        let back: Vec<String> = unsafe {
            let argv = CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut n);
            assert!(!argv.is_null());
            let v = (1..n as usize)
                .map(|i| (*argv.add(i)).to_string().unwrap())
                .collect();
            LocalFree(Some(HLOCAL(argv as _)));
            v
        };
        assert_eq!(back, args);
        assert_eq!(join_args(Vec::new()), [0]);
    }

    /// Runs the `child` test below in a copy of this test program without administrator rights
    /// (a filtered token at medium integrity, like a normal start) and returns its exit code.
    fn run_unelevated(mode: &str, event: &str) -> u32 {
        run_child_unelevated("single::tests::child", &format!("{mode}|{event}"))
    }

    /// `test` finds `job` in the variable `CHILD_VAR`.
    pub(crate) fn run_child_unelevated(test: &str, job: &str) -> u32 {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _one = ONE_AT_A_TIME.lock().unwrap();
        let exe = std::env::current_exe().unwrap().into_os_string();
        let rest = ["--exact", test, "--ignored", "--nocapture"].map(OsString::from);
        let mut line = join_args(std::iter::once(exe).chain(rest));
        std::env::set_var(CHILD_VAR, job);
        let made = crate::launch::start_restricted(
            PCWSTR::null(),
            &mut line,
            PROCESS_CREATION_FLAGS(0),
            PCWSTR::null(),
            None,
        );
        std::env::remove_var(CHILD_VAR);
        let made = made.unwrap();
        unsafe {
            let (process, _thread) = (Owned::new(made.hProcess), Owned::new(made.hThread));
            assert!(signalled(*process, 30_000), "child did not finish");
            let mut code = 1;
            GetExitCodeProcess(*process, &mut code).unwrap();
            code
        }
    }

    /// Not a test of its own: the body of the unelevated child process. Does nothing when run directly.
    #[test]
    #[ignore = "helper run by the admin tests in a child process"]
    fn child() {
        let Ok(job) = std::env::var(CHILD_VAR) else {
            return;
        };
        let (mode, name) = job.split_once('|').unwrap();
        match mode {
            "ping" => {}
            "signal" => assert!(signal(name)),
            "running" => assert!(running(name)),
            "foreign" => assert!(!signal(name) && !running(name)),
            "wait" => {
                let wname = wide(name);
                let opened = unsafe {
                    OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(wname.as_ptr()))
                };
                assert_eq!(opened.unwrap_err().code(), E_ACCESSDENIED);
            }
            other => panic!("unknown mode {other}"),
        }
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_run_then_signalled() {
        let (dir, name) = (temp("run"), event_name("run"));
        let Start::Run(guard) = start_in(&dir, true, &name) else {
            panic!("expected Run");
        };
        assert_eq!(guard.data_dir(), Some(full(&dir).as_path()));
        assert!(dir.join("lock").exists());
        assert!(!signalled(guard.show_event(), 0));
        // Asking whether we run does not show the window; a start without admin rights does.
        assert_eq!(run_unelevated("running", &name), 0);
        assert!(!signalled(guard.show_event(), 0));
        assert_eq!(run_unelevated("signal", &name), 0);
        assert!(signalled(guard.show_event(), 1000));
        // Auto reset: the wait above cleared it. A second elevated start finds the lock held.
        assert!(!signalled(guard.show_event(), 0));
        assert!(matches!(start_in(&dir, true, &name), Start::Signalled));
        assert!(signalled(guard.show_event(), 1000));
        drop(guard);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_refuses_inherited_folder_and_junction() {
        let (plain, target, link) = (temp("inherited"), temp("jtarget"), temp("jlink"));
        fs::create_dir(&plain).unwrap();
        fs::create_dir(&target).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        for (dir, name) in [(&plain, "inherited"), (&link, "junction")] {
            let Start::Run(guard) = start_in(dir, true, &event_name(name)) else {
                panic!("expected Run for {name}");
            };
            assert_eq!(guard.data_dir(), None, "{name}");
        }
        assert!(!plain.join("lock").exists() && !target.join("lock").exists());
        fs::remove_dir(&link).unwrap();
        fs::remove_dir(&target).unwrap();
        fs::remove_dir(&plain).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_refused_folder_still_runs_one_copy() {
        let (dir, name) = (temp("refused"), event_name("refused"));
        fs::create_dir(&dir).unwrap();
        let Start::Run(guard) = start_in(&dir, true, &name) else {
            panic!("expected Run");
        };
        assert_eq!(guard.data_dir(), None);
        // No lock file: the event decides, and it is ours, so the second copy signals and leaves.
        assert!(matches!(start_in(&dir, true, &name), Start::Signalled));
        assert!(signalled(guard.show_event(), 1000));
        drop(guard);
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_child_cannot_wait_on_event() {
        let (dir, name) = (temp("wait"), event_name("wait"));
        let Start::Run(guard) = start_in(&dir, true, &name) else {
            panic!("expected Run");
        };
        assert_eq!(run_unelevated("wait", &name), 0);
        drop(guard);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_parent_cannot_be_swapped() {
        // The parent is an ordinary folder that normal users can write to.
        let (parent, moved, name) = (temp("parent"), temp("parent-moved"), event_name("parent"));
        let dir = parent.join("data");
        fs::create_dir(&parent).unwrap();
        let Start::Run(guard) = start_in(&dir, true, &name) else {
            panic!("expected Run");
        };
        assert_eq!(guard.data_dir(), Some(full(&dir).as_path()));
        assert!(fs::rename(&parent, &moved).is_err(), "parent renamed");
        assert!(
            fs::rename(&dir, parent.join("data2")).is_err(),
            "folder renamed"
        );
        assert!(fs::remove_dir_all(&parent).is_err(), "parent deleted");
        assert!(dir.join("lock").exists() && !moved.exists());
        drop(guard);
        fs::rename(&parent, &moved).unwrap();
        fs::remove_dir_all(&moved).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_busy_lock_and_foreign_event() {
        let (dir, name) = (temp("busy"), event_name("busy"));
        let Start::Run(guard) = start_in(&dir, true, &name) else {
            panic!("expected Run");
        };
        // A squatter's event: a normal start must not take it for a running copy.
        let other = event_name("busy-foreign");
        let wother = wide(&other);
        let _theirs =
            unsafe { Owned::new(CreateEventW(None, true, true, PCWSTR(wother.as_ptr())).unwrap()) };
        assert_eq!(run_unelevated("foreign", &other), 0);
        // Lock held and no event of ours under that name: retried for about 2 s, then Signalled.
        let began = Instant::now();
        assert!(matches!(start_in(&dir, true, &other), Start::Signalled));
        assert!(began.elapsed() >= Duration::from_millis(1900));
        assert!(!signalled(guard.show_event(), 0));
        drop(guard);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_debug_privilege() {
        enable_debug_privilege().unwrap();
    }
}
