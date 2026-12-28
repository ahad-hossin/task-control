//! Starts programs. Nothing gets administrator rights from us unless the caller asks for them.

use std::ffi::c_void;
use std::path::{Component, Path, Prefix};
use std::ptr::{addr_of, null_mut};

use windows::core::{s, w, Owned, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, GetAce, GetSecurityDescriptorDacl,
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, SetTokenInformation,
    TokenDefaultDacl, TokenElevation, TokenIntegrityLevel, WinMediumLabelSid, ACCESS_ALLOWED_ACE,
    ACL, DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, LUA_TOKEN, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_DELETE_CHILD,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcessId,
    InitializeProcThreadAttributeList, OpenProcess, OpenProcessToken, ResumeThread,
    TerminateProcess, UpdateProcThreadAttribute, CREATE_NEW_CONSOLE, CREATE_NO_WINDOW,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_CREATE_PROCESS, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTF_FORCEOFFFEEDBACK, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, STARTUPINFOW,
};
use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows::Win32::UI::Shell::SHEvaluateSystemCommandTemplate;
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

use crate::lang;
use crate::reg::{self, Root};
use crate::single::{own_token, process_sid, token_value, user_name, user_sid, wide, Sd};

const NOT_A_PROGRAM: &str = n!("Type the name or path of a program");
const HIGH_INTEGRITY: u32 = 0x3000;

/// What a command means, to be shown before it is started. `run` starts exactly this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The full path of the program.
    pub path: String,
    /// The command line it gets: the quoted path and the arguments.
    pub line: String,
    /// An ordinary program may have put the file there, or may have said that this name means it.
    /// With administrator rights it could then do anything.
    pub writable: bool,
}

/// The rights a started program got.
#[derive(Debug, PartialEq, Eq)]
pub enum Rights {
    /// Those of the desktop user.
    User,
    /// Ours without the administrator part, as the account named here.
    Reduced(String),
    Admin,
}

/// Starts a program that `find` found and returns its process ID. `donors`: process IDs to borrow
/// the user's rights from, best first. Without `admin` the program never gets administrator rights.
pub fn run(found: &Found, admin: bool, donors: &[u32]) -> Result<(u32, Rights), String> {
    start(found, admin, donors, CREATE_NEW_CONSOLE)
}

/// Like `run` without administrator rights, but keeps hold of the process, which has no window of
/// its own. `sid`: the user it has to run as; as anybody else it is ended before its first line.
pub(crate) fn run_held(
    found: &Found,
    donors: &[u32],
    sid: &str,
) -> Result<(u32, Owned<HANDLE>), String> {
    let (pid, process, _) = start_limited(found, donors, CREATE_NO_WINDOW, Some(sid))?;
    Ok((pid, process))
}

/// Opens a page in the browser of the user. Explorer does it, with the rights of the desktop, so that
/// a browser never gets ours. `page` is one of our own, never what somebody typed or sent.
pub fn open_page(page: &'static str) -> Result<(), String> {
    let path = format!(r"{}\explorer.exe", crate::apps::windows_dir());
    let found = Found {
        line: format!("\"{path}\" \"{page}\""),
        path,
        writable: false,
    };
    // No test opens a window.
    if cfg!(test) {
        return Ok(());
    }
    let donors: Vec<u32> = shell_pid().into_iter().collect();
    run(&found, false, &donors).map(|_| ())
}

/// The process of the taskbar and desktop. `None` when no shell runs.
pub fn shell_pid() -> Option<u32> {
    let mut pid = 0;
    // SAFETY: plain calls; a null window leaves `pid` at 0.
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Lets the user choose a program. The text is ready for the command box. Blocks until closed.
pub fn browse() -> Option<String> {
    // In a process of its own, as for file locks: the window loads other programs' extensions.
    let path = crate::system::locks::pick(false)?
        .into_os_string()
        .into_string()
        .ok()?;
    Some(if path.contains(' ') {
        format!("\"{path}\"")
    } else {
        path
    })
}

/// Says what a typed command starts: a program of Windows, one with that name in "App Paths", or
/// the file at a full path. Blocks while a slow drive answers.
pub fn find(command: &str) -> Result<Found, String> {
    let refused = || lang::get(NOT_A_PROGRAM).to_string();
    let command = command.trim();
    let (name, rest) = match command.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').ok_or_else(refused)?,
        None if existing(command).is_some() => (command, ""),
        None => match (split_path(command), command.split_once(' ')) {
            (Some(split), _) => split,
            // Not the first word with ".exe" behind it: that is the planted `C:\My.exe`.
            (None, Some((word, _))) if is_path(word) => return Err(refused()),
            (None, split) => split.unwrap_or((command, "")),
        },
    };
    let (path, by_user) = if is_path(name) {
        (existing(name).ok_or_else(refused)?, false)
    } else {
        by_name(name).ok_or_else(refused)?
    };
    let lower = path.to_ascii_lowercase();
    // No scripts: `cmd` would be found through our own, elevated, environment.
    if !(lower.ends_with(".exe") || lower.ends_with(".com")) || !Path::new(&path).is_absolute() {
        return Err(refused());
    }
    Ok(Found {
        line: format!("\"{path}\" {}", rest.trim_start())
            .trim_end()
            .into(),
        writable: by_user || others_can_change(Path::new(&path)),
        path,
    })
}

/// An unquoted path and its arguments. The path is the longest beginning that is a file: Windows
/// takes the shortest, so that `C:\My.exe` would start instead of `C:\My Tools\x.exe`.
fn split_path(command: &str) -> Option<(&str, &str)> {
    command
        .rmatch_indices(' ')
        .map(|(at, _)| command.split_at(at))
        .find(|(path, _)| Path::new(path).is_absolute() && is_file(path))
}

fn is_path(name: &str) -> bool {
    name.contains(['\\', '/', ':'])
}

/// Not a folder. A link counts as a file: an app of the Store is one that cannot be followed.
fn is_file(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir())
}

/// The normal form of a full path if a file is there, also without its `.exe`.
fn existing(path: &str) -> Option<String> {
    let path = Path::new(path.trim_end());
    if !path.is_absolute() {
        return None;
    }
    let path = std::path::absolute(path).ok()?.into_os_string();
    let path = path.into_string().ok()?;
    [path.clone(), path + ".exe"]
        .into_iter()
        .find(|p| is_file(p))
}

/// The file that a bare name means, and whether an ordinary program can have chosen it. A program
/// of Windows comes first, whatever the user's own "App Paths" say.
fn by_name(name: &str) -> Option<(String, bool)> {
    let exe = format!("{name}.exe");
    let windows = crate::apps::windows_dir();
    let in_windows = [format!(r"{windows}\System32"), windows.into()]
        .into_iter()
        .flat_map(|dir| [format!(r"{dir}\{name}"), format!(r"{dir}\{exe}")])
        .find(|path| !name.is_empty() && !windows.is_empty() && Path::new(path).is_file());
    if let Some(path) = in_windows {
        return Some((path, false));
    }
    let (mut app, mut line) = (PWSTR::null(), PWSTR::null());
    // SAFETY: both texts are read while they live and freed once.
    let path = unsafe {
        let template = HSTRING::from(format!("\"{name}\""));
        SHEvaluateSystemCommandTemplate(&template, &mut app, Some(&mut line), None).ok()?;
        let path = app.to_string();
        CoTaskMemFree(Some(app.0.cast()));
        CoTaskMemFree(Some(line.0.cast()));
        path.ok()?
    };
    let by_user = [name, &exe].iter().any(|name| {
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{name}");
        reg::exists(Root::User, &key).unwrap_or(true)
    });
    Some((path, by_user))
}

/// Whether a program without administrator rights may change the file, put another in its place or
/// a library beside it. Also true if Windows does not say, and on a drive that is not fixed.
fn others_can_change(path: &Path) -> bool {
    let Ok(real) = std::fs::canonicalize(path) else {
        return true;
    };
    let fixed = match real.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::VerbatimDisk(d) => {
                let root = wide(format!(r"{}:\", d as char));
                // SAFETY: the text ends in NUL and outlives the call.
                unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_FIXED }
            }
            _ => false,
        },
        _ => false,
    };
    // The path as given too: a link in it could be pointed elsewhere.
    !fixed
        || [path, &real].into_iter().any(|path| {
            path.ancestors().enumerate().any(|(above, part)| {
                let mut rights = FILE_DELETE_CHILD.0
                    | (DELETE | WRITE_DAC | WRITE_OWNER).0
                    | (GENERIC_ALL | GENERIC_WRITE).0;
                if above < 2 {
                    // The file and its own folder. For a file these mean writing and appending.
                    rights |= (FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY).0;
                }
                others_have(part, rights)
            })
        })
}

/// Whether anyone but Administrators, SYSTEM and Windows' installer owns the file or folder or has
/// one of `rights` to it. Rules that deny do not count, so it is rather true than false.
fn others_have(path: &Path, rights: u32) -> bool {
    const ALLOW: [u8; 2] = [0, 9]; // plain, and with a condition
    const DENY: [u8; 2] = [1, 10];
    let path = wide(path);
    let (mut owner, mut acl) = (PSID::default(), null_mut::<ACL>());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `owner` and `acl` point into `sd`, which is freed after their last use.
    unsafe {
        let Ok(file) = CreateFileW(
            PCWSTR(path.as_ptr()),
            READ_CONTROL.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        ) else {
            return true;
        };
        let file = Owned::new(file);
        let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let (owner_to, acl_to) = (Some(&raw mut owner), Some(&raw mut acl));
        let to = Some(&raw mut sd);
        if GetSecurityInfo(
            *file,
            SE_FILE_OBJECT,
            info,
            owner_to,
            None,
            acl_to,
            None,
            to,
        ) != ERROR_SUCCESS
        {
            return true;
        }
        let have = !trusted(owner)
            || acl.is_null()
            || (0..u32::from((*acl).AceCount)).any(|i| {
                let mut ace = null_mut();
                if GetAce(acl, i, &mut ace).is_err() {
                    return true;
                }
                let ace = ace as *const ACCESS_ALLOWED_ACE;
                let head = (*ace).Header;
                if u32::from(head.AceFlags) & INHERIT_ONLY_ACE.0 != 0
                    || DENY.contains(&head.AceType)
                {
                    return false;
                }
                !ALLOW.contains(&head.AceType)
                    || (*ace).Mask & rights != 0
                        && !trusted(PSID(addr_of!((*ace).SidStart) as *mut c_void))
            });
        LocalFree(Some(HLOCAL(sd.0)));
        have
    }
}

/// # Safety
/// `sid` must be null or a valid SID.
unsafe fn trusted(sid: PSID) -> bool {
    const TRUSTED: [&str; 3] = [
        "S-1-5-32-544",
        "S-1-5-18",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    ];
    let mut text = PWSTR::null();
    // SAFETY: as promised above; the text is freed after its last use.
    unsafe {
        if sid.is_invalid() || ConvertSidToStringSidW(sid, &mut text).is_err() {
            return false;
        }
        let known = text
            .to_string()
            .is_ok_and(|t| TRUSTED.contains(&t.as_str()));
        LocalFree(Some(HLOCAL(text.0.cast())));
        known
    }
}

fn start(
    found: &Found,
    admin: bool,
    donors: &[u32],
    flags: PROCESS_CREATION_FLAGS,
) -> Result<(u32, Rights), String> {
    let (app, mut line) = (wide(&found.path), wide(&found.line));
    let app = PCWSTR(app.as_ptr());
    let failed = |e: windows::core::Error| e.message();
    if admin {
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut made = PROCESS_INFORMATION::default();
        // SAFETY: `app` and `line` end in NUL and outlive the call.
        unsafe {
            CreateProcessW(
                app,
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                flags | CREATE_UNICODE_ENVIRONMENT,
                None,
                PCWSTR::null(),
                &startup,
                &mut made,
            )
            .map_err(failed)?;
            drop((Owned::new(made.hProcess), Owned::new(made.hThread)));
        }
        return Ok((made.dwProcessId, Rights::Admin));
    }
    start_limited(found, donors, flags, None).map(|(pid, _, rights)| (pid, rights))
}

/// Without administrator rights, and as the user `sid` if one is given.
fn start_limited(
    found: &Found,
    donors: &[u32],
    flags: PROCESS_CREATION_FLAGS,
    sid: Option<&str>,
) -> Result<(u32, Owned<HANDLE>, Rights), String> {
    let (app, mut line) = (wide(&found.path), wide(&found.line));
    let app = PCWSTR(app.as_ptr());
    let failed = |e: windows::core::Error| e.message();
    // Suspended, so that it runs no line before its rights are checked.
    let flags = flags | CREATE_SUSPENDED;
    let (made, rights) = match donors.iter().find_map(|&pid| donor(pid)) {
        Some(parent) => (
            start_child_of(&parent, app, &mut line, flags)?,
            Rights::User,
        ),
        None => {
            let (domain, name) = user_name().map_err(failed)?;
            let profile = std::env::var_os("USERPROFILE").map(HSTRING::from);
            let dir = profile
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
            let made = start_restricted(app, &mut line, flags, dir, None).map_err(failed)?;
            (made, Rights::Reduced(format!("{domain}\\{name}")))
        }
    };
    // SAFETY: the handles are new and ours.
    let process = unsafe {
        let (process, thread) = (Owned::new(made.hProcess), Owned::new(made.hThread));
        let user = sid.is_none_or(|sid| process_sid(*process).is_ok_and(|s| s == sid));
        if !limited(*process) || !user || ResumeThread(*thread) == u32::MAX {
            let _ = TerminateProcess(*process, 1);
            return Err(if user {
                t!("Could not start it without administrator rights").into()
            } else {
                t!("Could not start it as the user of this desktop").into()
            });
        }
        process
    };
    Ok((made.dwProcessId, process, rights))
}

/// A process whose rights a new program may take: ours to open, in our session, not elevated.
fn donor(pid: u32) -> Option<Owned<HANDLE>> {
    let (mut theirs, mut ours) = (0, 0);
    // SAFETY: the numbers outlive the calls; the handle is new.
    unsafe {
        let right = PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION;
        // First, since no other process can get this ID while the handle is open.
        let process = Owned::new(OpenProcess(right, false, pid).ok()?);
        ProcessIdToSessionId(pid, &mut theirs).ok()?;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut ours).ok()?;
        (theirs == ours && limited(*process)).then_some(process)
    }
}

/// Not elevated and below high integrity. False if Windows does not say.
pub(crate) fn limited(process: HANDLE) -> bool {
    let mut token = HANDLE::default();
    // SAFETY: the handle is closed by `Owned`.
    let token = unsafe {
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        Owned::new(token)
    };
    let elevated = token_value::<TOKEN_ELEVATION>(&token, TokenElevation);
    elevated.is_ok_and(|e| e.TokenIsElevated == 0)
        && integrity(*token).is_some_and(|level| level < HIGH_INTEGRITY)
}

fn integrity(token: HANDLE) -> Option<u32> {
    // The SID lies behind the label, in the same buffer.
    let mut buf = [0u64; 16];
    let (size, mut len) = (size_of_val(&buf) as u32, 0);
    // SAFETY: the size is that of `buf`, which does not move while the SID is read.
    unsafe {
        let to = Some(buf.as_mut_ptr() as *mut c_void);
        GetTokenInformation(token, TokenIntegrityLevel, to, size, &mut len).ok()?;
        let sid = (*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL)).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        Some(*GetSidSubAuthority(sid, u32::from(count).checked_sub(1)?))
    }
}

/// Starts it as a child of `parent`, so that it gets that process's token and environment.
fn start_child_of(
    parent: &Owned<HANDLE>,
    app: PCWSTR,
    line: &mut [u16],
    flags: PROCESS_CREATION_FLAGS,
) -> Result<PROCESS_INFORMATION, String> {
    let env = environment(**parent)?;
    let dir = variable(&env, "USERPROFILE");
    let dir = dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
    let startup = STARTUPINFOW::default();
    let parent = (
        PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
        (&**parent as *const HANDLE).cast(),
        size_of::<HANDLE>(),
    );
    // SAFETY: `parent`, `env` and the texts outlive the call.
    unsafe {
        create_with(
            None,
            &[parent],
            startup,
            app,
            line,
            flags,
            Some(env.as_ptr().cast()),
            dir,
        )
    }
    .map_err(|e| e.message())
}

/// `CreateProcessW` with more attributes, each as its kind, its value and the size of that, and with
/// the rights of `token` instead of ours if there is one. The new process inherits handles only if
/// `startup` has some; name them in the attributes too. The caller owns the two handles.
///
/// # Safety
/// The attributes, the texts, which end in NUL, and the environment must live until it returns.
#[allow(clippy::too_many_arguments)] // those of Windows
pub(crate) unsafe fn create_with(
    token: Option<HANDLE>,
    attributes: &[(u32, *const c_void, usize)],
    startup: STARTUPINFOW,
    app: PCWSTR,
    line: &mut [u16],
    flags: PROCESS_CREATION_FLAGS,
    env: Option<*const c_void>,
    dir: PCWSTR,
) -> windows::core::Result<PROCESS_INFORMATION> {
    // Room for none is not described.
    let (count, mut size) = (attributes.len().max(1) as u32, 0);
    // SAFETY: asks for the size only, and fails by design.
    let _ = unsafe { InitializeProcThreadAttributeList(None, count, None, &mut size) };
    let mut buf = vec![0u64; size.div_ceil(8)];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
    let inherit = startup.dwFlags.contains(STARTF_USESTDHANDLES);
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            ..startup
        },
        lpAttributeList: list,
    };
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: the list lies in `buf`; the rest is the caller's promise.
    unsafe {
        InitializeProcThreadAttributeList(Some(list), count, None, &mut size)?;
        let result = attributes
            .iter()
            .try_for_each(|&(kind, value, size)| {
                let value = Some(value);
                UpdateProcThreadAttribute(list, 0, kind as usize, value, size, None, None)
            })
            .and_then(|()| {
                let line = Some(PWSTR(line.as_mut_ptr()));
                let flags = flags | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
                let (startup, made) = (&startup.StartupInfo, &mut made);
                match token {
                    Some(_) => CreateProcessAsUserW(
                        token, app, line, None, None, inherit, flags, env, dir, startup, made,
                    ),
                    None => CreateProcessW(
                        app, line, None, None, inherit, flags, env, dir, startup, made,
                    ),
                }
            });
        DeleteProcThreadAttributeList(list);
        result?;
    }
    Ok(made)
}

/// The environment the user of `process` gets at sign-in: entries ending in NUL, then one more.
pub(crate) fn environment(process: HANDLE) -> Result<Vec<u16>, String> {
    let mut token = HANDLE::default();
    // SAFETY: the handle is closed by `Owned`.
    let token = unsafe {
        OpenProcessToken(process, TOKEN_QUERY | TOKEN_DUPLICATE, &mut token)
            .map_err(|_| t!("Windows did not give the user's settings"))?;
        Owned::new(token)
    };
    environment_of(*token)
}

/// The same for the user of a token.
pub(crate) fn environment_of(token: HANDLE) -> Result<Vec<u16>, String> {
    type Create = unsafe extern "system" fn(*mut *mut c_void, HANDLE, BOOL) -> BOOL;
    type Destroy = unsafe extern "system" fn(*const c_void) -> BOOL;
    let failed = || t!("Windows did not give the user's settings").to_string();
    // SAFETY: the types are those of the functions; only the system folder is searched. The block is
    // copied before it is destroyed.
    unsafe {
        let dll = LoadLibraryExW(w!("userenv.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|_| failed())?;
        let create = GetProcAddress(dll, s!("CreateEnvironmentBlock")).ok_or_else(failed)?;
        let destroy = GetProcAddress(dll, s!("DestroyEnvironmentBlock")).ok_or_else(failed)?;
        let create: Create = std::mem::transmute(create);
        let destroy: Destroy = std::mem::transmute(destroy);
        let mut block = null_mut();
        if !create(&mut block, token, false.into()).as_bool() {
            return Err(failed());
        }
        let from = block as *const u16;
        let mut len = 0;
        while *from.add(len) != 0 || *from.add(len + 1) != 0 {
            len += 1;
        }
        let copy = std::slice::from_raw_parts(from, len + 2).to_vec();
        let _ = destroy(block);
        Ok(copy)
    }
}

/// The value of `name` in an environment block, ending in NUL.
fn variable(block: &[u16], name: &str) -> Option<Vec<u16>> {
    block.split(|&c| c == 0).find_map(|entry| {
        let at = entry.iter().position(|&c| c == u16::from(b'='))?;
        String::from_utf16_lossy(&entry[..at])
            .eq_ignore_ascii_case(name)
            .then(|| entry[at + 1..].iter().copied().chain(Some(0)).collect())
    })
}

/// Starts it with our own token less the administrator part, at medium integrity. `app` may be
/// null. It inherits nothing but `output`, which has to be inheritable, as its error output. The
/// caller owns the two handles.
pub(crate) fn start_restricted(
    app: PCWSTR,
    line: &mut [u16],
    flags: PROCESS_CREATION_FLAGS,
    dir: PCWSTR,
    output: Option<HANDLE>,
) -> windows::core::Result<PROCESS_INFORMATION> {
    let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    let token = own_token(access)?;
    let rules = format!("D:(A;;GA;;;SY)(A;;GA;;;{})", user_sid()?);
    let rules = Sd::parse(&rules).ok_or_else(windows::core::Error::from_thread)?;
    let mut low = HANDLE::default();
    let mut sid = [0u32; 17];
    let mut sid_len = size_of_val(&sid) as u32;
    let startup = output.map_or_else(STARTUPINFOW::default, |output| STARTUPINFOW {
        dwFlags: STARTF_USESTDHANDLES | STARTF_FORCEOFFFEEDBACK,
        hStdError: output,
        ..Default::default()
    });
    let given = output.as_ref().map(|output| {
        (
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            (output as *const HANDLE).cast(),
            size_of::<HANDLE>(),
        )
    });
    // SAFETY: the buffers outlive the calls and the sizes are theirs.
    unsafe {
        CreateRestrictedToken(*token, LUA_TOKEN, None, None, None, &mut low)?;
        let low = Owned::new(low);
        let medium = PSID(sid.as_mut_ptr() as _);
        CreateWellKnownSid(WinMediumLabelSid, None, Some(medium), &mut sid_len)?;
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: medium,
                Attributes: 0x20, // SE_GROUP_INTEGRITY
            },
        };
        let label_len = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + sid_len;
        SetTokenInformation(
            *low,
            TokenIntegrityLevel,
            &label as *const _ as _,
            label_len,
        )?;
        // Ours lets only administrators use what the program makes. Without this it could not use its
        // own console, and Windows would end it with 0xC0000142.
        let (mut has, mut dacl, mut by_default) = (BOOL::default(), null_mut(), BOOL::default());
        GetSecurityDescriptorDacl(rules.get(), &mut has, &mut dacl, &mut by_default)?;
        let rules = TOKEN_DEFAULT_DACL { DefaultDacl: dacl };
        SetTokenInformation(
            *low,
            TokenDefaultDacl,
            &rules as *const _ as _,
            size_of_val(&rules) as u32,
        )?;
        create_with(
            Some(*low),
            given.as_slice(),
            startup,
            app,
            line,
            flags,
            None,
            dir,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use crate::single::is_elevated;

    fn text(wide: &[u16]) -> String {
        String::from_utf16_lossy(&wide[..wide.len() - 1])
    }

    fn folder(name: &str) -> PathBuf {
        crate::recorder::test_dir(&format!("launch {name}"))
    }

    /// Not a test of its own: the started program. It writes what rights it has, then, as a donor,
    /// stays while its file is there.
    #[test]
    #[ignore = "started by other tests"]
    fn child() {
        let Some(file) = std::env::args().find_map(|a| a.strip_prefix("job:").map(PathBuf::from))
        else {
            return;
        };
        // SAFETY: the pseudo handle of this process.
        let me = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        let report = format!(
            "{}|{}|{}",
            limited(me),
            is_elevated(),
            std::env::var("USERPROFILE").unwrap_or_default()
        );
        let part = file.with_extension("part");
        std::fs::write(&part, report).unwrap();
        std::fs::rename(&part, &file).unwrap();
        let begun = Instant::now();
        let stay = std::env::args().any(|a| a == "job-stays");
        while stay && file.exists() && begun.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn command(file: &Path) -> Found {
        find(&format!(
            "\"{}\" --exact launch::tests::child --ignored \"job:{}\"",
            std::env::current_exe().unwrap().display(),
            file.display()
        ))
        .unwrap()
    }

    /// Waits for the report of a `child`: whether it is limited, elevated, and its profile.
    fn report(file: &Path, pid: u32) -> (bool, bool, String) {
        use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess};
        // SAFETY: plain calls; the handle, which keeps the exit code, is closed by `Owned`.
        let process = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map(|p| Owned::new(p))
        };
        let begun = Instant::now();
        loop {
            if let Ok(text) = std::fs::read_to_string(file) {
                let mut parts = text.split('|');
                let mut next = || parts.next().unwrap().to_string();
                return (next() == "true", next() == "true", next());
            }
            if begun.elapsed() > Duration::from_secs(30) {
                let mut code = 0;
                let ended = process
                    .as_ref()
                    .map(|p| unsafe { GetExitCodeProcess(**p, &mut code) });
                let there: Vec<_> = std::fs::read_dir(file.parent().unwrap())
                    .unwrap()
                    .map(|f| f.unwrap().file_name())
                    .collect();
                // 0x103: it still runs.
                panic!("no report, {ended:?}, exit code {code:#x}, there is {there:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Starts a `child` without a window and returns its rights and its report.
    fn started(name: &str, admin: bool, donors: &[u32]) -> (Rights, (bool, bool, String)) {
        let dir = folder(name);
        let file = dir.join("report");
        let (pid, rights) = start(&command(&file), admin, donors, CREATE_NO_WINDOW).unwrap();
        assert_ne!(pid, 0);
        let got = report(&file, pid);
        let _ = std::fs::remove_dir_all(&dir);
        (rights, got)
    }

    #[test]
    fn a_command_becomes_a_program_and_its_line() {
        let notepad = format!(r"{}\System32\notepad.exe", crate::apps::windows_dir());
        // Also when "App Paths" of the user has the name, as on a PC with the Notepad of the Store.
        for (command, rest) in [
            ("notepad", ""),
            (" \"notepad\" ", ""),
            ("notepad.exe  a \"b c\"", " a \"b c\""),
            ("\"notepad\" a", " a"),
            (notepad.trim_end_matches(".exe"), ""),
        ] {
            let found = find(command).unwrap();
            assert_eq!(found.path, notepad, "{command}");
            assert_eq!(found.line, format!("\"{notepad}\"{rest}"));
            assert!(!found.writable, "{command}");
        }

        let dir = folder("a folder with spaces");
        let copy = dir.join("my program.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let copy = copy.display().to_string();
        let found = find(&format!("\"{copy}\" one \"two words\"")).unwrap();
        assert_eq!(found.line, format!("\"{copy}\" one \"two words\""));
        assert!(found.path == copy && found.writable);

        for name in ["notes.txt", "script.bat"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        for refused in [
            format!("\"{}\"", dir.join("notes.txt").display()),
            format!("\"{}\"", dir.join("script.bat").display()),
            format!("\"{copy}"),
            "https://example.com".into(),
            "no such program 4711".into(),
            r"windows\notepad.exe".into(),
            "\"\"".into(),
            "".into(),
        ] {
            assert_eq!(find(&refused).unwrap_err(), NOT_A_PROGRAM, "{refused}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planted_file_is_not_taken_for_an_unquoted_path() {
        let dir = folder("planted");
        std::fs::create_dir(dir.join("My Tools")).unwrap();
        std::fs::write(dir.join("My.exe"), "planted").unwrap();
        let wanted = dir.join(r"My Tools\x y.exe").display().to_string();
        // Not there: refused, and not the planted one.
        assert_eq!(find(&wanted).unwrap_err(), NOT_A_PROGRAM);
        std::fs::write(&wanted, "wanted").unwrap();
        for (command, rest) in [
            (wanted.clone(), ""),
            (wanted.replace('\\', "/"), ""),
            (wanted.trim_end_matches(".exe").into(), ""),
            (format!(r"{wanted} C:\a\b.exe -c"), r" C:\a\b.exe -c"),
        ] {
            let found = find(&command).unwrap();
            assert_eq!(found.path, wanted, "{command}");
            assert_eq!(found.line, format!("\"{wanted}\"{rest}"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The user's "App Paths" are such a place, even if they lead to a program of Windows.
    #[test]
    fn a_name_that_the_user_registered_is_told() {
        let name = format!("tc-test-{}", std::process::id());
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{name}.exe");
        let notepad = format!(r"{}\System32\notepad.exe", crate::apps::windows_dir());
        reg::create(Root::User, &key, true).unwrap();
        reg::set_text(Root::User, &key, "", &notepad).unwrap();
        let found = [find(&name), find(&format!("\"{name}\" a"))];
        reg::delete_key(Root::User, &key).unwrap();
        for found in found {
            // With administrator rights Windows does not look at the user's names.
            if is_elevated() && found.is_err() {
                continue;
            }
            let found = found.unwrap();
            assert!(found.writable && found.path.eq_ignore_ascii_case(&notepad));
        }
        assert!(find(&name).is_err());
    }

    #[test]
    fn a_variable_is_read_from_a_block() {
        let block: Vec<u16> = "=C:=C:\\\0A=1\0UserProfile=C:\\Users\\a b\0\0"
            .encode_utf16()
            .collect();
        let got = variable(&block, "USERPROFILE").unwrap();
        assert_eq!(text(&got), r"C:\Users\a b");
        assert_eq!(variable(&block, "none"), None);
    }

    #[test]
    fn the_first_usable_donor_is_taken() {
        // SAFETY: plain call.
        let own = unsafe { GetCurrentProcessId() };
        // 0 is the idle process, 4 the system: neither can be borrowed from.
        assert!(donor(0).is_none() && donor(4).is_none());
        assert_eq!(donor(own).is_some(), !is_elevated());
        if !is_elevated() {
            let (rights, (limited, elevated, profile)) = started("donor", false, &[4, own]);
            assert_eq!(rights, Rights::User);
            assert!(limited && !elevated && !profile.is_empty());
        }
    }

    #[test]
    fn without_a_donor_it_still_has_no_administrator_rights() {
        let (rights, (limited, elevated, profile)) = started("restricted", false, &[]);
        assert!(matches!(rights, Rights::Reduced(account) if account.contains('\\')));
        assert!(limited && !elevated && !profile.is_empty());
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_child_of_a_limited_donor_is_limited() {
        assert!(is_elevated());
        let dir = folder("admin donor");
        let stays = dir.join("donor");
        let mut stay = command(&stays);
        stay.line += " job-stays";
        let (donor_pid, _) = start(&stay, false, &[], CREATE_NO_WINDOW).unwrap();
        assert!(report(&stays, donor_pid).0);
        let (rights, (limited, elevated, profile)) = started("admin child", false, &[donor_pid]);
        std::fs::remove_file(&stays).unwrap();
        assert_eq!(rights, Rights::User);
        assert!(limited && !elevated && !profile.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_child_is_elevated_only_when_asked() {
        assert!(is_elevated());
        let (rights, (limited, elevated, _)) = started("asked", true, &[]);
        assert_eq!(rights, Rights::Admin);
        assert!(!limited && elevated);
        let (rights, (limited, elevated, _)) = started("not asked", false, &[]);
        assert!(matches!(rights, Rights::Reduced(_)));
        assert!(limited && !elevated);
    }

    /// On a PC with a desktop: the shell, and without it `sihost.exe`, lend the user's rights.
    #[test]
    #[ignore = "needs a signed-in desktop"]
    fn pc_the_shell_and_sihost_are_donors() {
        let shell = shell_pid().expect("no shell");
        let out = std::process::Command::new("tasklist")
            .args(["/fi", "imagename eq sihost.exe", "/fo", "csv", "/nh"])
            .output()
            .unwrap();
        let sihost: Vec<u32> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.split("\",\"").nth(1)?.parse().ok())
            .collect();
        for (name, donors) in [("shell", vec![shell]), ("sihost", sihost)] {
            let (rights, (limited, elevated, profile)) = started(name, false, &donors);
            assert_eq!(rights, Rights::User, "{name}");
            assert!(limited && !elevated && !profile.is_empty(), "{name}");
        }
    }
}
