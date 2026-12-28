//! Questions about the windows of other programs. All of them are answered by Windows itself: none
//! sends a message or waits, so a program that hangs cannot hold us up.

use std::sync::OnceLock;

use windows::core::{s, w, Owned, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, TRUE};
use windows::Win32::System::Diagnostics::Debug::CheckRemoteDebuggerPresent;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowThreadProcessId, InternalGetWindowText, IsHungAppWindow, IsWindowVisible, GW_OWNER,
};

/// Seconds after which Windows itself says that a window hangs.
pub(super) const WINDOWS_WAITS: i64 = 5;

/// Whether Windows shows a picture in place of this window, as it does with one that hangs. The
/// window itself may be hidden then. Without that function: no.
fn has_ghost(hwnd: HWND) -> bool {
    type Ghost = unsafe extern "system" fn(HWND) -> HWND;
    static GHOST: OnceLock<Option<Ghost>> = OnceLock::new();
    let ghost = GHOST.get_or_init(|| {
        // SAFETY: the library is loaded for as long as we run, and this is the type of the function,
        // which is in no header.
        unsafe {
            let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
            let f = GetProcAddress(user32, s!("GhostWindowFromHungWindow"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                Ghost,
            >(f))
        }
    });
    // SAFETY: a window that is gone has none.
    ghost.is_some_and(|f| !unsafe { f(hwnd) }.is_invalid())
}

fn pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: the number outlives the call; 0 stays for a window that is gone.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// A main window with a name, as a person sees it. Minimized counts.
fn is_main(hwnd: HWND) -> bool {
    let mut title = [0u16; 2];
    // SAFETY: the buffer's length is passed with it. `InternalGetWindowText` sends no message.
    unsafe {
        !GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid())
            && InternalGetWindowText(hwnd, &mut title) > 0
    }
}

unsafe extern "system" fn hanging(hwnd: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `list` is that of `hung`, alive for the whole `EnumWindows` call. The rest are plain
    // questions about a window.
    unsafe {
        if IsHungAppWindow(hwnd).as_bool()
            && (IsWindowVisible(hwnd).as_bool() || has_ghost(hwnd))
            && is_main(hwnd)
            && !suspended(hwnd)
        {
            let list = &mut *(list.0 as *mut Vec<u32>);
            list.push(pid(hwnd));
        }
    }
    TRUE
}

/// The window of a Store app that Windows has put to sleep is no window that hangs.
fn suspended(hwnd: HWND) -> bool {
    let mut class = [0u16; 32];
    // SAFETY: the buffer's length is passed with it.
    let n = unsafe { GetClassNameW(hwnd, &mut class) }.clamp(0, 32) as usize;
    String::from_utf16_lossy(&class[..n]) == "Windows.UI.Core.CoreWindow"
}

/// The processes with a window that has not reacted for `WINDOWS_WAITS`.
pub(super) fn hung() -> Vec<u32> {
    let mut pids: Vec<u32> = Vec::new();
    // SAFETY: the callback runs only during this call, on this thread.
    let _ = unsafe { EnumWindows(Some(hanging), LPARAM(&raw mut pids as isize)) };
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// The processes with a main window, also one on another desktop.
pub(super) fn windows() -> Vec<u32> {
    unsafe extern "system" fn each(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: as in `hanging`.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() && is_main(hwnd) {
                (*(list.0 as *mut Vec<u32>)).push(pid(target(hwnd)));
            }
        }
        TRUE
    }
    let mut pids: Vec<u32> = Vec::new();
    // SAFETY: the callback runs only during this call, on this thread.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut pids as isize)) };
    pids
}

/// The window of the app in the frame that Windows puts around a Store app, else the window itself.
fn target(hwnd: HWND) -> HWND {
    // SAFETY: a plain question.
    let core = unsafe {
        FindWindowExW(
            Some(hwnd),
            None,
            w!("Windows.UI.Core.CoreWindow"),
            PCWSTR::null(),
        )
    };
    core.ok().filter(|c| !c.is_invalid()).unwrap_or(hwnd)
}

/// The window in front and its process. `last`: the answer before, which is given again for the same
/// window.
pub(super) fn front(last: Option<(isize, u32)>) -> Option<(isize, u32)> {
    // SAFETY: a plain question.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let id = hwnd.0 as isize;
    last.filter(|l| l.0 == id)
        .or_else(|| Some((id, pid(target(hwnd)))))
}

/// Somebody looks into this program with a debugger, and has stopped it.
pub(super) fn debugged(pid: u32) -> bool {
    let mut yes = BOOL(0);
    // SAFETY: the handle is closed by `Owned`, and the answer outlives the call.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) else {
            return false;
        };
        let process = Owned::new(process);
        CheckRemoteDebuggerPresent(*process, &mut yes).is_ok() && yes.as_bool()
    }
}
