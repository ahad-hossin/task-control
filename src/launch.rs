//! Starts programs. Nothing gets administrator rights from us unless the caller asks for them.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows::core::{s, w, Owned, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, GetSidSubAuthority, GetSidSubAuthorityCount,
    GetTokenInformation, SetTokenInformation, TokenElevation, TokenIntegrityLevel,
    WinMediumLabelSid, LUA_TOKEN, PSID, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcessId,
    InitializeProcThreadAttributeList, OpenProcess, OpenProcessToken, ResumeThread,
    TerminateProcess, UpdateProcThreadAttribute, CREATE_NEW_CONSOLE, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_CREATE_PROCESS, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTUPINFOEXW,
    STARTUPINFOW,
};
use windows::Win32::UI::Shell::SHEvaluateSystemCommandTemplate;
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

use crate::single::{own_token, token_value, user_name};

const NOT_A_PROGRAM: &str = "Type the name or path of a program";
const HIGH_INTEGRITY: u32 = 0x3000;

/// The rights a started program got.
#[derive(Debug, PartialEq, Eq)]
pub enum Rights {
    /// Those of the desktop user.
    User,
    /// Ours without the administrator part, as the account named here.
    Reduced(String),
    Admin,
}

/// Starts a program with its arguments and returns its process ID. `donors`: process IDs to borrow
/// the user's rights from, best first. Without `admin` the program never gets administrator rights.
pub fn run(command: &str, admin: bool, donors: &[u32]) -> Result<(u32, Rights), String> {
    start(command, admin, donors, CREATE_NEW_CONSOLE)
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

/// The program file and the command line for it, both ending in NUL.
fn resolve(command: &str) -> Result<(Vec<u16>, Vec<u16>), String> {
    let refused = || NOT_A_PROGRAM.to_string();
    let (mut app, mut line) = (PWSTR::null(), PWSTR::null());
    // SAFETY: both texts are read while they live and freed once.
    unsafe {
        let template = HSTRING::from(system_first(command.trim()));
        SHEvaluateSystemCommandTemplate(&template, &mut app, Some(&mut line), None)
            .map_err(|_| refused())?;
        let take = |p: PWSTR| {
            let text: Vec<u16> = p.as_wide().iter().copied().chain(Some(0)).collect();
            CoTaskMemFree(Some(p.0.cast()));
            text
        };
        let (app, line) = (take(app), take(line));
        let name = String::from_utf16_lossy(&app[..app.len() - 1]).to_ascii_lowercase();
        // No scripts: `cmd` would be found through our own, elevated, environment.
        if !(name.ends_with(".exe") || name.ends_with(".com")) {
            return Err(refused());
        }
        Ok((app, line))
    }
}

/// A bare name of a program of Windows means that one, whatever the user's own "App Paths" or
/// PATH say: with `admin` they would decide what gets administrator rights.
fn system_first(command: &str) -> String {
    let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
    let windows = std::env::var("SystemRoot").unwrap_or_default();
    if windows.is_empty() || name.is_empty() || name.contains(['\\', '/', ':', '"', '%']) {
        return command.into();
    }
    let exe = if name.contains('.') {
        name.to_string()
    } else {
        format!("{name}.exe")
    };
    [
        format!(r"{windows}\System32\{exe}"),
        format!(r"{windows}\{exe}"),
    ]
    .into_iter()
    .find(|path| std::path::Path::new(path).is_file())
    .map_or_else(|| command.into(), |path| format!("\"{path}\" {rest}"))
}

fn start(
    command: &str,
    admin: bool,
    donors: &[u32],
    flags: PROCESS_CREATION_FLAGS,
) -> Result<(u32, Rights), String> {
    let (app, mut line) = resolve(command)?;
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
            let made = start_restricted(app, &mut line, flags, dir).map_err(failed)?;
            (made, Rights::Reduced(format!("{domain}\\{name}")))
        }
    };
    // SAFETY: the handles are new and ours.
    unsafe {
        let (process, thread) = (Owned::new(made.hProcess), Owned::new(made.hThread));
        if !limited(*process) || ResumeThread(*thread) == u32::MAX {
            let _ = TerminateProcess(*process, 1);
            return Err("Could not start it without administrator rights".into());
        }
    }
    Ok((made.dwProcessId, rights))
}

/// A process whose rights a new program may take: ours to open, in our session, not elevated.
fn donor(pid: u32) -> Option<Owned<HANDLE>> {
    let (mut theirs, mut ours) = (0, 0);
    // SAFETY: the numbers outlive the calls; the handle is new.
    unsafe {
        ProcessIdToSessionId(pid, &mut theirs).ok()?;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut ours).ok()?;
        let right = PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION;
        let process = Owned::new(OpenProcess(right, false, pid).ok()?);
        (theirs == ours && limited(*process)).then_some(process)
    }
}

/// Not elevated and below high integrity. False if Windows does not say.
fn limited(process: HANDLE) -> bool {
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
    let failed = |e: windows::core::Error| e.message();

    let mut size = 0;
    // SAFETY: asks for the size only, and fails by design.
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
    let mut buf = vec![0u64; size.div_ceil(8)];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: the list lies in `buf`; `parent`, `env` and the texts outlive the calls.
    unsafe {
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).map_err(failed)?;
        let result = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            Some((&**parent as *const HANDLE).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )
        .and_then(|()| {
            let startup = STARTUPINFOEXW {
                StartupInfo: STARTUPINFOW {
                    cb: size_of::<STARTUPINFOEXW>() as u32,
                    ..Default::default()
                },
                lpAttributeList: list,
            };
            CreateProcessW(
                app,
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                flags | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                Some(env.as_ptr().cast()),
                dir,
                &startup.StartupInfo,
                &mut made,
            )
        });
        DeleteProcThreadAttributeList(list);
        result.map_err(failed)?;
    }
    Ok(made)
}

/// The environment the user of `process` gets at sign-in: entries ending in NUL, then one more.
fn environment(process: HANDLE) -> Result<Vec<u16>, String> {
    type Create = unsafe extern "system" fn(*mut *mut c_void, HANDLE, BOOL) -> BOOL;
    type Destroy = unsafe extern "system" fn(*const c_void) -> BOOL;
    let failed = || "Windows did not give the user's settings".to_string();
    // SAFETY: the types are those of the functions; only the system folder is searched. The block is
    // copied before it is destroyed.
    unsafe {
        let dll = LoadLibraryExW(w!("userenv.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|_| failed())?;
        let create = GetProcAddress(dll, s!("CreateEnvironmentBlock")).ok_or_else(failed)?;
        let destroy = GetProcAddress(dll, s!("DestroyEnvironmentBlock")).ok_or_else(failed)?;
        let create: Create = std::mem::transmute(create);
        let destroy: Destroy = std::mem::transmute(destroy);
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY | TOKEN_DUPLICATE, &mut token)
            .map_err(|_| failed())?;
        let token = Owned::new(token);
        let mut block = null_mut();
        if !create(&mut block, *token, false.into()).as_bool() {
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
/// null. The caller owns the two handles.
pub(crate) fn start_restricted(
    app: PCWSTR,
    line: &mut [u16],
    flags: PROCESS_CREATION_FLAGS,
    dir: PCWSTR,
) -> windows::core::Result<PROCESS_INFORMATION> {
    let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
    let token = own_token(access)?;
    let mut low = HANDLE::default();
    let mut sid = [0u32; 17];
    let mut sid_len = size_of_val(&sid) as u32;
    let mut made = PROCESS_INFORMATION::default();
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
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        CreateProcessAsUserW(
            Some(*low),
            app,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            dir,
            &startup,
            &mut made,
        )?;
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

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

    fn command(file: &Path) -> String {
        format!(
            "\"{}\" --exact launch::tests::child --ignored \"job:{}\"",
            std::env::current_exe().unwrap().display(),
            file.display()
        )
    }

    /// Waits for the report of a `child`: whether it is limited, elevated, and its profile.
    fn report(file: &Path) -> (bool, bool, String) {
        let begun = Instant::now();
        loop {
            if let Ok(text) = std::fs::read_to_string(file) {
                let mut parts = text.split('|');
                let mut next = || parts.next().unwrap().to_string();
                return (next() == "true", next() == "true", next());
            }
            assert!(begun.elapsed() < Duration::from_secs(30), "no report");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Starts a `child` without a window and returns its rights and its report.
    fn started(name: &str, admin: bool, donors: &[u32]) -> (Rights, (bool, bool, String)) {
        let dir = folder(name);
        let file = dir.join("report");
        let (pid, rights) = start(&command(&file), admin, donors, CREATE_NO_WINDOW).unwrap();
        assert_ne!(pid, 0);
        let got = report(&file);
        let _ = std::fs::remove_dir_all(&dir);
        (rights, got)
    }

    #[test]
    fn a_command_becomes_a_program_and_its_line() {
        let windows = std::env::var("SystemRoot").unwrap().to_ascii_lowercase();
        let (app, _) = resolve("notepad").unwrap();
        assert_eq!(
            text(&app).to_ascii_lowercase(),
            format!(r"{windows}\system32\notepad.exe")
        );

        let exe = std::env::current_exe().unwrap();
        let dir = folder("a folder with spaces");
        let copy = dir.join("my program.exe");
        std::fs::copy(&exe, &copy).unwrap();
        let (app, line) = resolve(&format!("\"{}\" one \"two words\"", copy.display())).unwrap();
        assert!(text(&app).ends_with("my program.exe"), "{}", text(&app));
        assert!(
            text(&line).ends_with("one \"two words\""),
            "{}",
            text(&line)
        );
        assert!(text(&line).starts_with('"'), "{}", text(&line));

        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        std::fs::write(dir.join("script.bat"), "x").unwrap();
        for refused in [
            format!("\"{}\"", dir.join("notes.txt").display()),
            format!("\"{}\"", dir.join("script.bat").display()),
            "https://example.com".into(),
            "no such program 4711".into(),
            "".into(),
        ] {
            assert_eq!(resolve(&refused).unwrap_err(), NOT_A_PROGRAM, "{refused}");
        }
        let _ = std::fs::remove_dir_all(&dir);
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
        let line = format!("{} job-stays", command(&stays));
        let (donor_pid, _) = start(&line, false, &[], CREATE_NO_WINDOW).unwrap();
        assert!(report(&stays).0);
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
