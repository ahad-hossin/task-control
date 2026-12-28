//! Controller window: tray, hotkey, power, clock, Explorer restart, show/hide. T13.

pub mod actions;
pub mod ai_panel;
pub mod appicons;
pub mod apps;
pub mod axis;
pub mod badges;
pub mod choices;
pub mod compare;
pub mod cost;
pub mod details;
pub mod dialog;
pub mod event_panel;
pub mod events;
pub mod fmt;
#[cfg(test)]
mod gallery;
pub mod game;
pub mod gfx;
pub mod graph;
pub mod icons;
pub mod installed;
pub mod keys;
pub mod kit;
pub mod list;
pub mod monitor;
pub mod motion;
pub mod notifications;
pub mod overload;
pub mod pace;
pub mod pagefile;
pub mod parts;
pub mod power;
pub mod procs;
pub mod run;
pub mod screens;
pub mod scroll;
pub mod settings;
pub mod strip;
pub mod system;
pub mod theme;
pub mod timebar;
mod tray;
pub mod uia;
pub mod ways;
pub mod welcome;
pub mod widgets;
pub mod window;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{w, Owned, Result, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    HANDLE, HWND, LPARAM, LRESULT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification,
};
use windows::Win32::System::Threading::{SetEvent, INFINITE};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, RegisterHotKey, SendInput, UnregisterHotKey, HOT_KEY_MODIFIERS, INPUT,
    INPUT_MOUSE, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN,
};
use windows::Win32::UI::Shell::{NIN_BALLOONUSERCLICK, NIN_SELECT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ai;
use crate::alerts::Cause;
use crate::lang::{self, Lang};
use crate::place;
use crate::recorder::{lock, NewAlert, Notice, Query, Shared, WriterMsg};
use crate::sample::{self, SamplerCmd};
use crate::setup::{self, CLASS};
use crate::single::{wide, Guard};
use crate::steady;
use icons::Seg;
use keys::Chord;
use tray::{Job, Tray};

// Tests run the real loop with a stand-in for the main window that is never shown.
#[cfg(test)]
use tests::Window;
#[cfg(not(test))]
use window::Window;

/// Posted to `Shared::ui_hwnd` by the sampler after each row. Passed on to the main window.
pub const WM_TICK: u32 = WM_APP + 1;
/// Posted when `Shared::notices` has a new entry.
///
/// The controller shows each entry once as a tray notification and leaves in the list what still
/// holds: `DiskOk` goes away together with the `DiskLow` it ends, `Say` is over once it is shown,
/// and an entry that is there already is not kept twice. So the banners of the Monitor screen are
/// the entries of `Shared::notices`, read at every draw. Only the controller may remove entries,
/// because it counts how many it has shown; a banner the user closes has to be remembered by the
/// screen.
pub const WM_NOTICE: u32 = WM_APP + 2;
/// Posted by the writer when `Shared::replies` has a new entry. Passed on to the main window.
pub const WM_QUERY_DONE: u32 = WM_APP + 3;
/// Posted when `Shared::settings` has changed. Passed on to the main window.
pub const WM_SETTINGS: u32 = WM_APP + 5;
/// Settings waits for a new shortcut (`wParam` 1), so ours are released, or no longer does (0).
pub const WM_KEYS: u32 = WM_APP + 6;
/// From Explorer: something was done with the tray icon.
const WM_TRAY: u32 = WM_APP + 4;
/// From `steady::hang`: is somebody there?
pub const WM_PULSE: u32 = WM_APP + 7;

/// Request ID of the query that tells the controller a flush is through. Not for other queries.
const FLUSHED: u64 = u64::MAX;
/// How long a suspend waits for the flush. Windows gives a program about 2 seconds.
const FLUSH_WAIT: Duration = Duration::from_millis(1500);

/// `uID` of the tray icon: there is one.
const ID: u32 = 1;
/// Enter or Space on the tray icon: `NIN_SELECT | NINF_KEY`, which the crate leaves out.
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
/// Flags that come within this time are told by one tray notification.
const TOGETHER: Duration = Duration::from_secs(60);
/// At least so long lies between two tray notifications about alerts of our own.
const SPARING: Duration = Duration::from_secs(600);

const CMD_OPEN: usize = 1;
const CMD_EXIT: usize = 2;
const CMD_PAUSE: usize = 3;

/// The setting and default of each shortcut: show the window, pause. Shortcut `i` is registered
/// as `i + 1` or `i + 3`, so that a new one is taken before the old one is given up.
const SHORTCUTS: [(&str, Option<Chord>); 2] = [
    (
        "hotkey_show",
        Some(Chord {
            mods: MOD_WIN.0 | MOD_CONTROL.0,
            vk: b'A' as u16,
        }),
    ),
    ("hotkey_pause", None),
];

#[derive(Clone, Default)]
struct Slot {
    /// The `RegisterHotKey` ID and keys that work now.
    held: Option<(i32, Chord)>,
    /// What was asked for last, so that a refused one is told once.
    tried: Option<Chord>,
    /// The setting's text that goes with `held`.
    text: String,
}

/// Runs the controller window until Exit and returns the exit code. `dpi_override` comes from `--dpi`.
///
/// `stop` ends the recorder threads. It runs exactly once before this returns: at the end of the
/// session inside the handler, because Windows may end the process as soon as that returns, and
/// otherwise after the loop. The main window is closed before it, so what the window saves on
/// closing still reaches the writer.
pub fn run_message_loop(
    shared: Arc<Shared>,
    guard: &Guard,
    dpi_override: Option<u32>,
    stop: Box<dyn FnOnce()>,
) -> i32 {
    if place::window_was_open() {
        // SAFETY: the event is open as long as the guard.
        let _ = unsafe { SetEvent(guard.show_event()) };
    }
    run(shared, guard.show_event(), dpi_override, stop)
}

fn run(shared: Arc<Shared>, show: HANDLE, dpi: Option<u32>, stop: Box<dyn FnOnce()>) -> i32 {
    sample::go_first();
    let hwnd = match create_window() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            eprintln!("no controller window: {e}");
            stop();
            return 1;
        }
    };
    let ctl = Controller::new(shared, dpi, hwnd, stop);
    // SAFETY: `ctl` stays where it is until the pointer is cleared below, before the window goes.
    // Everything else is a plain call on our own window, on its thread.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const ctl as isize);
        // Explorer runs without admin rights, and its messages are kept from an elevated window
        // unless they are let through. Neither of these can do more than a click on the icon.
        for msg in [ctl.taskbar_created, WM_TRAY] {
            let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
        }
        let power = RegisterSuspendResumeNotification(HANDLE(hwnd.0), DEVICE_NOTIFY_WINDOW_HANDLE);
        ctl.shared.ui_hwnd.store(hwnd.0 as isize, Relaxed);
        ctl.watch.set(steady::watch(&ctl.shared));
        ctl.shortcuts();
        // The settings may have been read before there was a window to tell.
        ai::follow(&ctl.shared);
        ai::decide::refresh(&ctl.shared);
        // Also shows the notices from before there was a window to post to.
        ctl.add_icon();

        ctl.pump(show);

        ctl.shut_down();
        ctl.shared.ui_hwnd.store(0, Relaxed);
        ctl.release_keys();
        if let Ok(power) = power {
            let _ = UnregisterSuspendResumeNotification(power);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
    0
}

/// A top-level window that is never shown. Not a message-only window: those get no broadcasts.
fn create_window() -> Result<HWND> {
    let class = wide(CLASS);
    // SAFETY: `class` outlives both calls. Registering the class again fails and leaves the first one.
    unsafe {
        let module = GetModuleHandleW(None)?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        });
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            w!("Task Control"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: null, or the `Controller` that `run` keeps alive while the pointer is set. Only a
    // shared reference is made, so a message that arrives inside another one is no problem.
    let ctl = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Controller).as_ref() };
    ctl.and_then(|ctl| ctl.handle(msg, w, l))
        .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

/// Everything that changes is in a `Cell`, and no lock is held across a call into Windows: the
/// tray menu lets other messages in.
struct Controller {
    shared: Arc<Shared>,
    dpi: Option<u32>,
    hwnd: HWND,
    taskbar_created: u32,
    /// The main window, null while there is none. Read it through `main`.
    main: Cell<HWND>,
    opening: Cell<bool>,
    /// The user has been told that the window does not open.
    open_failed: Cell<bool>,
    /// Taken by whoever stops the recorder, so it runs once.
    stop: Cell<Option<Box<dyn FnOnce()>>>,
    /// Set by `shut_down`: nothing is handled any more.
    over: Cell<bool>,
    /// Size the tray icon was made in.
    icon_px: Cell<i32>,
    tray: Tray,
    /// Until the recorder stops.
    watch: Cell<Option<steady::Watch>>,
    /// Message time of the last click on the tray icon that counted.
    last_click: Cell<Option<u32>>,
    in_menu: Cell<bool>,
    suspended: Cell<bool>,
    paused: Cell<bool>,
    /// The language of the window and the tray.
    spoken: Cell<Lang>,
    /// `alerts_gen` as it was last looked at.
    alerts: Cell<u32>,
    slots: RefCell<[Slot; 2]>,
    /// An installation that waits for it has been told that all this works.
    said_alive: Cell<Option<Option<bool>>>,
    /// The settings file has been read, so a changed shortcut is the user's doing.
    loaded: Cell<bool>,
}

impl Controller {
    fn new(
        shared: Arc<Shared>,
        dpi: Option<u32>,
        hwnd: HWND,
        stop: Box<dyn FnOnce()>,
    ) -> Controller {
        let tray = Tray::start(shared.clone(), hwnd);
        Controller {
            shared,
            dpi,
            hwnd,
            // SAFETY: a static string.
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            main: Cell::default(),
            opening: Cell::default(),
            open_failed: Cell::default(),
            stop: Cell::new(Some(stop)),
            over: Cell::default(),
            icon_px: Cell::default(),
            tray,
            watch: Cell::default(),
            last_click: Cell::default(),
            in_menu: Cell::default(),
            suspended: Cell::default(),
            paused: Cell::default(),
            spoken: Cell::new(lang::chosen()),
            alerts: Cell::default(),
            slots: RefCell::default(),
            said_alive: Cell::default(),
            loaded: Cell::default(),
        }
    }

    /// Handles messages and the show event until Exit or the end of the session.
    fn pump(&self, show: HANDLE) {
        let mut handles = &[show][..];
        let mut msg = MSG::default();
        while !self.over.get() {
            // SAFETY: the handle is open as long as the guard, which outlives this call; `msg` is
            // a local.
            unsafe {
                let woke = MsgWaitForMultipleObjectsEx(
                    Some(handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if woke == WAIT_FAILED {
                    // Only a bad event can do this, and it would again at once: go on without.
                    handles = &[];
                } else if woke == WAIT_OBJECT_0 && !handles.is_empty() {
                    self.show();
                }
                // One message for each wait, so a busy queue does not hold up the event.
                if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    self.main(); // forgets a window that has just closed
                }
            }
            // Settings only sets the flag, from a window on this thread.
            if !self.over.get() {
                self.set_paused(self.shared.paused.load(Relaxed));
                self.say_alive();
            }
        }
    }

    /// As soon as something was handled here, and once more when the writer knows how it is about the
    /// history, which can take long. It posts a message then, which leads here.
    fn say_alive(&self) {
        let open = self.shared.history.get().copied();
        if self.said_alive.replace(Some(open)) != Some(open) {
            setup::alive(open);
        }
    }

    /// `None`: not ours, Windows handles it.
    fn handle(&self, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        if self.over.get() {
            return None;
        }
        match msg {
            WM_TICK => {
                self.look_for_alerts();
                self.pass_on(msg, w, l);
            }
            WM_SETTINGS => {
                self.shortcuts();
                ai::follow(&self.shared);
                self.pass_on(msg, w, l);
                self.follow_language();
            }
            WM_KEYS if w.0 != 0 => self.release_keys(),
            WM_KEYS => self.shortcuts(),
            WM_QUERY_DONE => {
                // Drops what nobody will take: our own late answer, or every answer if the window
                // that asked is gone.
                let open = self.main().is_some();
                lock(&self.shared.replies).retain(|r| open && r.0 != FLUSHED);
                self.pass_on(msg, w, l);
            }
            WM_NOTICE => {
                self.tell_of_alerts();
                self.tray.send(Job::Notices);
            }
            WM_PULSE => self.shared.steady.pulse.store(w.0 as u32, Relaxed),
            // Even IDs are the pause shortcut.
            WM_HOTKEY if w.0 == 2 || w.0 == 4 => self.set_paused(!self.paused.get()),
            WM_HOTKEY => self.toggle(false),
            WM_TRAY => self.tray_event(l.0 as u32 & 0xFFFF, w),
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                if self.icon_px.get() != icon_px() {
                    self.add_icon();
                }
            }
            // From Explorer, when it has started and when the main display's scale has changed.
            m if m == self.taskbar_created => self.add_icon(),
            WM_POWERBROADCAST => {
                match w.0 as u32 {
                    PBT_APMSUSPEND => self.suspend(),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => self.resume(),
                    _ => {}
                }
                return Some(LRESULT(1));
            }
            WM_TIMECHANGE => self.sampler(SamplerCmd::ClockChanged),
            WM_QUERYENDSESSION => return Some(LRESULT(1)),
            WM_ENDSESSION => {
                // 0: another program stopped the shutdown, and recording just goes on.
                if w.0 != 0 {
                    self.shut_down();
                    self.quit();
                }
            }
            WM_CLOSE => self.quit(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn quit(&self) {
        // SAFETY: plain call. It also ends an open tray menu.
        unsafe { PostQuitMessage(0) };
    }

    /// What has to happen before the process may end. A second call does nothing.
    fn shut_down(&self) {
        let Some(stop) = self.stop.take() else {
            return;
        };
        self.over.set(true);
        place::note_window(self.main().is_some());
        self.watch.take(); // from here on the thread may well wait
        if let Some(main) = self.main() {
            Window::close(main);
        }
        self.tray.stop();
        // First, while the writer can still take what it has to store.
        ai::stop();
        stop();
    }

    // ----- Main window -----

    fn main(&self) -> Option<HWND> {
        let main = self.main.get();
        // SAFETY: takes any value. The window belongs to this thread, so it cannot go in between.
        if unsafe { IsWindow(Some(main)) }.as_bool() {
            return Some(main);
        }
        self.main.set(HWND::default());
        None
    }

    fn pass_on(&self, msg: u32, w: WPARAM, l: LPARAM) {
        if let Some(main) = self.main() {
            // SAFETY: posting to our own window.
            let _ = unsafe { PostMessageW(Some(main), msg, w, l) };
        }
    }

    /// Opens the main window, or brings it to the front.
    fn show(&self) {
        self.set_paused(false);
        if let Some(main) = self.main() {
            return bring_forward(main);
        }
        if self.opening.replace(true) {
            return;
        }
        let open = || Window::open(self.shared.clone(), self.dpi);
        let made = open().or_else(|_| {
            steady::memory::free_reserve();
            open()
        });
        match made {
            Ok(main) => {
                self.main.set(main);
                bring_forward(main);
            }
            Err(_) if !self.open_failed.get() => {
                self.open_failed.set(true);
                self.shared.notify(Notice::Say {
                    title: t!("The window could not be opened").into(), // lang: max 63
                    text: t!(
                        "Task Control keeps running in the tray. You can try to open it again."
                    )
                    .into(), // lang: max 255
                    warning: true,
                });
            }
            Err(_) => {}
        }
        self.opening.set(false);
    }

    /// After another language was chosen, the tray and the window begin again.
    fn follow_language(&self) {
        let now = lang::chosen();
        if now == self.spoken.get() {
            return;
        }
        // What cannot go now is tried again at the next change of the settings.
        if let Some(main) = self.main() {
            if !Window::remember(main) {
                return;
            }
            Window::close(main);
            self.show();
        }
        self.spoken.set(now);
        self.add_icon(); // for its text
    }

    fn toggle(&self, from_tray: bool) {
        match self.main() {
            Some(main) if in_front(main, from_tray) => Window::close(main),
            _ => self.show(),
        }
    }

    // ----- Pause -----

    /// Closes the window and stops recording, or records again.
    fn set_paused(&self, on: bool) {
        self.shared.paused.store(on, Relaxed);
        if self.paused.replace(on) == on {
            return;
        }
        if on {
            if let Some(main) = self.main() {
                Window::close(main);
            }
            let watch = lock(&self.shared.settings)
                .get("pause_rules")
                .is_none_or(|v| v != "0");
            self.sampler(SamplerCmd::Pause { watch });
        } else {
            self.sampler(SamplerCmd::Unpause);
        }
        self.add_icon(); // for its text
    }

    // ----- Shortcuts -----

    /// Registers what the settings ask for. A refused shortcut leaves the one before in place.
    fn shortcuts(&self) {
        for (i, (key, default)) in SHORTCUTS.into_iter().enumerate() {
            let settings = lock(&self.shared.settings);
            let text = settings.get(key).cloned().unwrap_or_default();
            drop(settings);
            let want = keys::load(&text).or(default);
            let mut slot = self.slots.borrow()[i].clone();
            if want == slot.held.map(|h| h.1) {
                slot.text = text;
                slot.tried = want;
            } else if slot.held.is_none() || want != slot.tried {
                slot.tried = want;
                let id = i as i32 + 1;
                let id = match slot.held {
                    Some((old, _)) if old == id => id + 2,
                    _ => id,
                };
                let taken = want.is_some_and(|c| {
                    let mods = HOT_KEY_MODIFIERS(c.mods) | MOD_NOREPEAT;
                    // SAFETY: our own window, on its thread.
                    unsafe { RegisterHotKey(Some(self.hwnd), id, mods, u32::from(c.vk)) }.is_err()
                });
                if !taken {
                    if let Some((old, _)) = slot.held {
                        // SAFETY: as above.
                        let _ = unsafe { UnregisterHotKey(Some(self.hwnd), old) };
                    }
                    slot.held = want.map(|c| (id, c));
                    slot.text = text;
                } else {
                    self.shared.notify(Notice::HotkeyTaken);
                    // Settings then shows what works.
                    if self.loaded.get() && slot.held.is_some() {
                        self.store(key, slot.text.clone());
                        slot.tried = slot.held.map(|h| h.1);
                    }
                }
            }
            self.slots.borrow_mut()[i] = slot;
        }
        self.loaded
            .set(self.loaded.get() || !lock(&self.shared.settings).is_empty());
    }

    fn release_keys(&self) {
        for slot in self.slots.borrow_mut().iter_mut() {
            if let Some((id, _)) = slot.held.take() {
                // SAFETY: our own window, on its thread.
                let _ = unsafe { UnregisterHotKey(Some(self.hwnd), id) };
            }
        }
    }

    fn store(&self, key: &str, value: String) {
        lock(&self.shared.settings).insert(key.into(), value.clone());
        if let Some(writer) = self.shared.writer.get() {
            let _ = writer.send(WriterMsg::Setting(key.into(), value));
        }
    }

    // ----- Tray -----

    /// Adds the tray icon, or draws it again, in the size for the taskbar's present scale.
    fn add_icon(&self) {
        self.icon_px.set(icon_px());
        let paused = self.paused.get();
        self.tray.send(Job::Icon { paused });
    }

    /// `at` holds the screen position of the click, or of the icon if the keyboard was used.
    fn tray_event(&self, event: u32, at: WPARAM) {
        match event {
            NIN_SELECT | NIN_KEYSELECT => {
                // SAFETY: plain calls.
                let (now, limit) = unsafe { (GetMessageTime() as u32, GetDoubleClickTime()) };
                if !repeated(self.last_click.get(), now, limit) {
                    self.last_click.set(Some(now));
                    self.toggle(true);
                }
            }
            // Where a new version is offered is above every page.
            NIN_BALLOONUSERCLICK => {
                self.show();
                if let Some(main) = self.main().filter(|_| self.tray.leads_to_alerts()) {
                    window::show_page(main, screens::Page::Notifications);
                }
            }
            WM_CONTEXTMENU => {
                let (x, y) = (at.0 as u16 as i16, (at.0 >> 16) as u16 as i16);
                self.menu(i32::from(x), i32::from(y));
            }
            _ => {}
        }
    }

    fn menu(&self, x: i32, y: i32) {
        if self.in_menu.replace(true) {
            return;
        }
        // SAFETY: our own window and menu, on this thread; `Owned` frees the menu.
        let chosen = unsafe {
            CreatePopupMenu().map_or(0, |menu| {
                let menu = Owned::new(menu);
                let _ = AppendMenuW(*menu, MF_STRING, CMD_OPEN, &HSTRING::from(t!("&Open")));
                let check = match self.paused.get() {
                    true => MF_CHECKED,
                    false => MF_UNCHECKED,
                };
                let _ = AppendMenuW(
                    *menu,
                    check,
                    CMD_PAUSE,
                    &HSTRING::from(t!("&Pause recording")),
                );
                let _ = AppendMenuW(*menu, MF_STRING, CMD_EXIT, &HSTRING::from(t!("E&xit")));
                // The menu closes on a click elsewhere only if its window is in front, and it
                // opens again properly only if that window gets one more message afterwards.
                let _ = SetForegroundWindow(self.hwnd);
                let side = match GetSystemMetrics(SM_MENUDROPALIGNMENT) {
                    0 => TPM_LEFTALIGN,
                    _ => TPM_RIGHTALIGN,
                };
                let how = side | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY;
                let chosen = TrackPopupMenu(*menu, how, x, y, None, self.hwnd, None).0;
                let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                chosen as usize
            })
        };
        self.in_menu.set(false);
        if self.over.get() {
            return; // the session ended while the menu was open
        }
        match chosen {
            CMD_OPEN => self.show(),
            CMD_PAUSE => self.set_paused(!self.paused.get()),
            CMD_EXIT => self.quit(),
            // Closed with Esc: the keyboard goes back to the tray. After a click elsewhere
            // another window is in front, and keeps it.
            _ if unsafe { GetForegroundWindow() } == self.hwnd => {
                self.tray.send(Job::Focus);
            }
            _ => {}
        }
    }

    // ----- Notices -----

    /// Has the writer thread tell what is new among the alerts, if they have changed.
    fn look_for_alerts(&self) {
        let gen = self.shared.alerts_gen.load(Relaxed);
        if self.alerts.replace(gen) == gen || self.shared.alerts_waiting.load(Relaxed) == 0 {
            return;
        }
        let shared = self.shared.clone();
        self.shared.write_db(Box::new(move |db| {
            notifications::tell_new(&shared, db).map(|()| crate::recorder::Reply::Done)
        }));
    }

    /// What waits in Alerts is told in the window. If the user does not have that in front of
    /// them, a tray notification follows.
    fn tell_of_alerts(&self) {
        let mut new: Vec<_> = lock(&self.shared.notices)
            .extract_if(.., |n| to_alerts(n))
            .collect();
        let Some(last) = new.last() else { return };
        let seen = self
            .main()
            .is_some_and(|main| window::tell(main, last) && in_front(main, false));
        let settings = lock(&self.shared.settings);
        if settings
            .get(notifications::NOTIFY)
            .is_some_and(|v| v == "0")
        {
            new.retain(of_ai);
        }
        drop(settings);
        // Heat and the health of a disk have tray notifications of their own.
        let twice = |a: &NewAlert| matches!(a.cause, Cause::Hot | Cause::DiskHealth);
        new.retain(|n| !matches!(n, Notice::Alert(a) if twice(a)));
        if !seen && !new.is_empty() {
            self.tray.send(Job::OfAlerts(new));
        }
    }

    // ----- Sleep and clock -----

    fn sampler(&self, cmd: SamplerCmd) {
        if let Some(tx) = self.shared.sampler.get() {
            let _ = tx.send(cmd);
        }
    }

    /// Stops sampling and waits, for a limited time, until the rows so far are written. A row
    /// that is being made right now stays in memory and is written after the sleep.
    fn suspend(&self) {
        // A top-level window that also registered for it may be told twice.
        if self.suspended.replace(true) {
            return;
        }
        self.sampler(SamplerCmd::Suspend);
        let Some(tx) = self.shared.writer.get() else {
            return;
        };
        let _ = tx.send(WriterMsg::Flush);
        // The writer works in order, so an answer means that the flush is through.
        if tx.send(WriterMsg::Query(Query::Bounds, FLUSHED)).is_err() {
            return;
        }
        let until = Instant::now() + FLUSH_WAIT;
        while Instant::now() < until {
            let mut replies = lock(&self.shared.replies);
            if let Some(at) = replies.iter().position(|r| r.0 == FLUSHED) {
                replies.remove(at);
                return;
            }
            drop(replies);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn resume(&self) {
        if self.suspended.replace(false) {
            self.sampler(SamplerCmd::Resume);
        }
    }
}

/// True for the second message of one action on the tray icon: Enter sends two, and so does a
/// double click. Without this the window would open and close again.
fn repeated(last: Option<u32>, now: u32, limit: u32) -> bool {
    last.is_some_and(|last| now.wrapping_sub(last) < limit)
}

/// Told once in the window, or else as a tray notification that leads to Alerts.
fn of_ai(notice: &Notice) -> bool {
    matches!(notice, Notice::Flags(_) | Notice::AiAsks(_))
}

/// The same for all that leads to Alerts.
fn to_alerts(notice: &Notice) -> bool {
    of_ai(notice) || matches!(notice, Notice::Alert(_))
}

/// An alert may be shown outside the window: the last one was `since` ago, and nothing fills the
/// screen. What may not is dropped, as the number in the window still says it.
fn may_tell_alert(since: Option<Duration>, full_screen: bool) -> bool {
    !full_screen && since.is_none_or(|t| t >= SPARING)
}

/// The first of `new` needs no tray notification of its own: one for the AI was shown `since`
/// ago, or a newer one follows. Each leads to everything that waits.
fn told_together(new: &[Notice], since: Option<Duration>) -> bool {
    let just = since.is_some_and(|t| t < TOGETHER);
    new.first().is_some_and(of_ai) && (just || new[1..].iter().any(of_ai))
}

/// Title and text of the tray notification.
fn notice_text(notice: &Notice) -> (&str, String) {
    let (title, text) = match notice {
        Notice::Say { title, text, .. } => return (title, text.clone()),
        Notice::DbRecovered(kept) => {
            let name = kept.file_name().unwrap_or_default().to_string_lossy();
            return (
                t!("History file was damaged"), // lang: max 63
                tf!("A new history was started. The old file was kept as {name}.", name = name), // lang: max 255
            );
        }
        Notice::FolderRefused(dir) => {
            return (
                t!("History is off"), // lang: max 63
                tf!(
                    "The data folder is not safe to use, so nothing is saved. Live values still \
                     work. Folder: {folder}",
                    folder = dir.display()
                ), // lang: max 255
            );
        }
        Notice::FolderMissing(dir) => {
            return (
                t!("History is off"), // lang: max 63
                tf!(
                    "Its folder cannot be found: {folder}. Is the drive connected? Open Settings to \
                     try again.",
                    folder = dir.display()
                ), // lang: max 255
            );
        }
        Notice::FolderRights(_) => (
            t!("History is off"), // lang: max 63
            t!(
                "Other programs were let into the data folder, so nothing is saved. Open Settings to \
                 repair it."
            ), // lang: max 255
        ),
        Notice::DbTooNew(_) => (
            t!("History is off"), // lang: max 63
            t!(
                "The history was made by a newer version of Task Control. Live values still work, \
                 but nothing is saved."
            ), // lang: max 255
        ),
        Notice::DbOff => (
            t!("History is off"), // lang: max 63
            t!("The history file could not be opened. Live values still work, but nothing is saved."), // lang: max 255
        ),
        Notice::RowsDropped => (
            t!("Some history is lost"), // lang: max 63
            t!(
                "The history file could not be written for an hour. New values are lost until it can \
                 be written again."
            ), // lang: max 255
        ),
        Notice::DiskLow => (
            t!("Disk almost full"), // lang: max 63
            t!("History is paused until there is more space."), // lang: max 255
        ),
        Notice::DiskOk => (
            t!("History is on again"), // lang: max 63
            t!("There is enough disk space, so values are saved again."), // lang: max 255
        ),
        Notice::SourceOff("net") => (
            t!("Network use per app is missing"), // lang: max 63
            t!(
                "Windows does not give these values right now. Task Control keeps trying. Everything \
                 else works."
            ), // lang: max 255
        ),
        Notice::SourceOff(_) => (
            t!("Some values are missing"), // lang: max 63
            t!("Windows does not give them right now. Everything else works."), // lang: max 255
        ),
        Notice::Flags(n) => {
            let text = tn!(
                n = *n,
                "One flag is waiting in Alerts.", // lang: max 255
                "{n} flags are waiting in Alerts."
            ); // lang: max 255
            return (t!("Your AI flagged something"), text); // lang: max 63
        }
        Notice::Alert(new) => {
            let text = match new.more {
                0 => new.text.clone(),
                more => {
                    let more = tn!(
                        n = more,
                        "One more waits in Alerts.",
                        "{n} more wait in Alerts."
                    ); // lang: max 255
                    let rest = BALLOON.1.saturating_sub(more.encode_utf16().count() + 1);
                    format!("{} {more}", within(&new.text, rest))
                }
            };
            return (&new.title, text);
        }
        Notice::AiAsks(name) => {
            return (
                t!("An AI wants to look at this PC"), // lang: max 63
                tf!("{name} asks. Allow it or not in Alerts.", name = name), // lang: max 255
            );
        }
        Notice::HotkeyTaken => (
            t!("A keyboard shortcut does not work"), // lang: max 63
            t!("It is already in use. Click the tray icon to open Task Control."), // lang: max 255
        ),
    };
    (title, text.into())
}

/// Leaves what still holds, once each. See `WM_NOTICE`.
fn settle(list: &mut Vec<Notice>) {
    for notice in std::mem::take(list) {
        if notice == Notice::DiskOk {
            list.retain(|n| *n != Notice::DiskLow);
        } else if matches!(notice, Notice::Say { .. }) {
            // Said once, and over with that.
        } else if to_alerts(&notice) || !list.contains(&notice) {
            // `tell_of_alerts` takes those.
            list.push(notice);
        }
    }
}

/// What Windows shows of the title and the text of a tray notification, in UTF-16.
const BALLOON: (usize, usize) = (63, 255);

/// `text`, or as much of it as `max` UTF-16 units hold: up to the end of a sentence, or else of a word.
fn within(text: &str, max: usize) -> Cow<'_, str> {
    if text.encode_utf16().count() <= max {
        return text.into();
    }
    let mut units = 0;
    let fits = text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > max
    });
    let head = &text[..fits.map_or(text.len(), |(at, _)| at)];
    // "z. B." is no end of a sentence. One right at the start would leave too little.
    let ends = text.match_indices([' ', '\n']).map(|(at, _)| at);
    let mut ends = ends.take_while(|at| *at <= head.len()).collect::<Vec<_>>();
    let sentence = |at: &&usize| {
        let word = text[..**at].rsplit(' ').next().unwrap_or_default();
        word.ends_with(['.', '!', '?']) && word.chars().count() > 3 && **at * 3 > head.len()
    };
    if let Some(at) = ends.iter().rev().find(sentence) {
        return text[..*at].into();
    }
    // The sign that something is missing needs a place too.
    ends.retain(|at| text[..*at].encode_utf16().count() < max);
    let at = ends.last().copied();
    let at = at.unwrap_or_else(|| head.char_indices().last().map_or(0, |(at, _)| at));
    format!(
        "{}\u{2026}",
        text[..at].trim_end_matches([',', ';', ':', ' '])
    )
    .into()
}

/// Copies what fits and leaves at least one zero at the end. `buf` must be all zero.
fn put_text(buf: &mut [u16], text: &str) {
    let mut at = 0;
    for c in text.chars() {
        let end = at + c.len_utf16();
        if end >= buf.len() {
            break;
        }
        c.encode_utf16(&mut buf[at..end]);
        at = end;
    }
}

// ----- In front or not -----

fn bring_forward(hwnd: HWND) {
    if cfg!(test) {
        return; // tests must not take the focus from the user
    }
    // SAFETY: plain calls on our own window; the input struct is a local.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() != hwnd {
            // Windows gives the front only to the program that had the last input. After a second
            // start that is not us, and our button would only flash in the taskbar. A mouse
            // message that moves nothing makes the last input ours.
            let nothing = INPUT {
                r#type: INPUT_MOUSE,
                ..Default::default()
            };
            SendInput(&[nothing], size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Whether the user has our window in front of them.
fn in_front(hwnd: HWND, from_tray: bool) -> bool {
    let on_top = || {
        let mut top = HWND::default();
        // SAFETY: the callback gets a pointer to a local that outlives the call.
        let _ = unsafe { EnumWindows(Some(first_ordinary), LPARAM(&raw mut top as isize)) };
        top == hwnd
    };
    // SAFETY: plain calls.
    let (minimized, active) = unsafe { (IsIconic(hwnd).as_bool(), GetForegroundWindow() == hwnd) };
    counts_as_front(minimized, active, from_tray, on_top)
}

/// A click on the tray icon has already made the taskbar the active window, so for that the order
/// of the windows decides.
fn counts_as_front(
    minimized: bool,
    active: bool,
    from_tray: bool,
    on_top: impl FnOnce() -> bool,
) -> bool {
    !minimized && (active || (from_tray && on_top()))
}

/// Stops at the topmost window that a user would call open. Always-on-top windows are passed
/// over, which the taskbar and its flyouts are, and so are hidden, minimized and helper windows.
unsafe extern "system" fn first_ordinary(hwnd: HWND, out: LPARAM) -> BOOL {
    let mut cloaked = 0u32;
    // SAFETY: `out` is the local in `in_front`; the attribute is a u32, as the size says.
    unsafe {
        let style = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let skipped = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if (style & skipped).0 != 0 || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()
        {
            return BOOL(1);
        }
        // Not drawn although "visible": on another virtual desktop, or a suspended store app.
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast::<c_void>(), 4);
        if cloaked != 0 {
            return BOOL(1);
        }
        *(out.0 as *mut HWND) = hwnd;
    }
    BOOL(0)
}

// ----- Icon -----

/// Side of a small icon at the taskbar's scale.
fn icon_px() -> i32 {
    // SAFETY: plain calls. Without a taskbar the scale of the main display is used.
    unsafe {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or_default();
        let dpi = match GetDpiForWindow(taskbar) {
            0 => GetDpiForSystem(),
            dpi => dpi,
        };
        GetSystemMetricsForDpi(SM_CXSMICON, dpi).clamp(16, 256)
    }
}

fn make_icon(px: i32) -> Result<Owned<HICON>> {
    // shortcut: always the default accent; ask the writer for the saved one if users miss it.
    let accent = theme::resolve(theme::Mode::Light, theme::Accent::Teal).accent;
    let bgra = icon_pixels(px as usize, accent.0);
    // One bit per pixel, in rows of whole words. All zero: the alpha of the colors decides.
    let mask = vec![0u8; (px as usize).div_ceil(16) * 2 * px as usize];
    // SAFETY: both buffers have the size that goes with `px`, and Windows copies them.
    unsafe { CreateIcon(None, px, px, 1, 32, mask.as_ptr(), bgra.as_ptr()).map(|i| Owned::new(i)) }
}

/// The `pulse` icon in white on a rounded square: BGRA, top row first, alpha not multiplied in.
///
/// Drawn here and not with Direct2D, which would stay loaded for one small picture. Only the line
/// of the icon is taken: its own frame would be a smudge at 16 pixels, and the square stands in.
fn icon_pixels(px: usize, fill: u32) -> Vec<u8> {
    let lines = pulse_lines();
    let side = px as f32;
    let bounds = |at: fn(&(f32, f32)) -> f32| {
        let all = lines.iter().flatten().map(at);
        all.fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
    };
    let ((x0, x1), (y0, y1)) = (bounds(|p| p.0), bounds(|p| p.1));
    // The line spans three quarters of the square and sits in its middle.
    let scale = side * 0.75 / (x1 - x0).max(1.0);
    let half_line = 0.75 * scale;
    let (half, round) = (side / 2.0, side * 0.22);

    let mut out = Vec::with_capacity(px * px * 4);
    for i in 0..px * px {
        let x = (i % px) as f32 + 0.5 - half;
        let y = (i / px) as f32 + 0.5 - half;
        // Distance to the edge of the rounded square, negative inside.
        let (qx, qy) = (x.abs() - half + round, y.abs() - half + round);
        let edge = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - round;
        let alpha = (0.5 - edge).clamp(0.0, 1.0);

        let p = (x / scale + (x0 + x1) / 2.0, y / scale + (y0 + y1) / 2.0);
        let near = lines
            .iter()
            .map(|l| distance(p, *l))
            .fold(f32::MAX, f32::min);
        let white = (half_line - near * scale + 0.5).clamp(0.0, 1.0);
        for shift in [0, 8, 16] {
            let c = ((fill >> shift) & 0xFF) as f32;
            out.push((c + (255.0 - c) * white).round() as u8);
        }
        out.push((alpha * 255.0).round() as u8);
    }
    out
}

/// The line of the `pulse` icon as short straight pieces, in the units of the file.
fn pulse_lines() -> Vec<[(f32, f32); 2]> {
    let xml = icons::ICONS.iter().find(|i| i.0 == "pulse").map(|i| i.1);
    let icon = xml.and_then(|xml| icons::parse(xml).ok());
    let mut lines = Vec::new();
    let mut from = (0.0, 0.0);
    let segs = icon
        .iter()
        .flat_map(|i| i.paths.first())
        .flat_map(|p| &p.segs);
    for seg in segs {
        match *seg {
            Seg::Move(x, y) => from = (x, y),
            Seg::Line(x, y) => {
                lines.push([from, (x, y)]);
                from = (x, y);
            }
            Seg::Cubic(x1, y1, x2, y2, x, y) => {
                let start = from;
                for i in 1..=8 {
                    let t = i as f32 / 8.0;
                    let u = 1.0 - t;
                    let mix = |a: f32, b: f32, c: f32, d: f32| {
                        u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
                    };
                    let to = (mix(start.0, x1, x2, x), mix(start.1, y1, y2, y));
                    lines.push([from, to]);
                    from = to;
                }
            }
            // The file has nothing else, which a test checks.
            _ => {}
        }
    }
    lines
}

/// From a point to a straight piece of line.
fn distance(p: (f32, f32), [a, b]: [(f32, f32); 2]) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = (dx * dx + dy * dy).max(f32::MIN_POSITIVE);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc::channel;
    use std::thread::{self, sleep};

    use windows::core::Error;
    use windows::Win32::System::Threading::CreateEventW;
    use windows::Win32::UI::Shell::{Shell_NotifyIconGetRect, NOTIFYICONIDENTIFIER};

    use super::gfx::testutil::{gui_objects, mb, memory};
    use super::*;
    use crate::model::Row;
    use crate::recorder::{self, spawn_writer, test_dir};

    thread_local! {
        static FAIL: Cell<bool> = const { Cell::new(false) };
    }

    /// Stand-in for the main window: never shown, counts `WM_TICK` in its user data. Its handle goes into
    /// `Shared::dev_gen`, which nothing here uses, so that the test's own thread can see it.
    pub(super) struct Window;

    impl Window {
        pub(super) fn open(shared: Arc<Shared>, _dpi: Option<u32>) -> Result<HWND> {
            if FAIL.get() {
                return Err(Error::empty());
            }
            unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                if m == WM_TICK {
                    let n = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) };
                    unsafe { SetWindowLongPtrW(h, GWLP_USERDATA, n + 1) };
                }
                unsafe { DefWindowProcW(h, m, w, l) }
            }
            unsafe {
                let module = GetModuleHandleW(None)?;
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: module.into(),
                    lpszClassName: w!("taskcontrol-stand-in"),
                    ..Default::default()
                });
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("taskcontrol-stand-in"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(module.into()),
                    None,
                )?;
                shared.dev_gen.store(hwnd.0 as u32, Relaxed);
                Ok(hwnd)
            }
        }

        pub(super) fn remember(_hwnd: HWND) -> bool {
            true
        }

        pub(super) fn close(hwnd: HWND) {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }

    /// Runs the loop on a thread of its own, and `act` with its window and show event meanwhile.
    /// `act` has to end the loop. Returns how often `stop` ran.
    fn drive(shared: &Arc<Shared>, fail: bool, act: impl FnOnce(HWND, HANDLE)) -> u32 {
        let show = unsafe { Owned::new(CreateEventW(None, false, false, None).unwrap()) };
        let stops = Arc::new(AtomicU32::new(0));
        let (event, count, to_run) = (show.0 as isize, stops.clone(), shared.clone());
        let ui = thread::spawn(move || {
            FAIL.set(fail);
            let stop = Box::new(move || {
                count.fetch_add(1, Relaxed);
            });
            assert_eq!(run(to_run, HANDLE(event as _), None, stop), 0);
        });
        until(|| shared.ui_hwnd.load(Relaxed) != 0);
        let hwnd = HWND(shared.ui_hwnd.load(Relaxed) as _);
        send(hwnd, WM_NULL, 0); // answered once the loop runs
        act(hwnd, *show);
        ui.join().unwrap();
        assert_eq!(shared.ui_hwnd.load(Relaxed), 0);
        stops.load(Relaxed)
    }

    fn until(done: impl Fn() -> bool) {
        let begun = Instant::now();
        while !done() {
            assert!(begun.elapsed() < Duration::from_secs(10), "nothing happens");
            sleep(Duration::from_millis(5));
        }
    }

    fn send(hwnd: HWND, msg: u32, w: usize) -> isize {
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(0))) }.0
    }

    fn post(hwnd: HWND, msg: u32) {
        unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)) }.unwrap();
    }

    fn in_tray(hwnd: HWND) -> bool {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: ID,
            ..Default::default()
        };
        unsafe { Shell_NotifyIconGetRect(&id) }.is_ok()
    }

    /// The stand-in's window, once it is open.
    fn stand_in(shared: &Shared) -> HWND {
        until(|| shared.dev_gen.load(Relaxed) != 0);
        HWND(shared.dev_gen.load(Relaxed) as usize as _)
    }

    fn ticks(main: HWND) -> isize {
        unsafe { GetWindowLongPtrW(main, GWLP_USERDATA) }
    }

    // ----- Without a desktop -----

    /// The loop itself, without a window: messages of the thread are enough.
    #[test]
    fn an_installation_hears_of_it_once_the_loop_runs() {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        let shared = Shared::new(None);
        let none = HWND::default();
        let ctl = Controller::new(shared.clone(), None, none, Box::new(|| ()));
        let show = unsafe { Owned::new(CreateEventW(None, false, false, None).unwrap()) };
        let pump = || {
            let thread = unsafe { GetCurrentThreadId() };
            for msg in [WM_NULL, WM_QUIT] {
                unsafe { PostThreadMessageW(thread, msg, WPARAM(0), LPARAM(0)) }.unwrap();
            }
            ctl.pump(*show);
        };
        assert_eq!(ctl.said_alive.get(), None);
        pump();
        assert_eq!(ctl.said_alive.get(), Some(None), "it is being opened");
        shared.history.set(true).unwrap();
        pump();
        assert_eq!(ctl.said_alive.get(), Some(Some(true)));
        ctl.tray.stop();
    }

    #[test]
    fn toggle_closes_only_a_window_that_is_in_front() {
        let covered = || false;
        let on_top = || true;
        // The hotkey asks for the active window only: a window under a full-screen game that is
        // always on top is not in front.
        assert!(counts_as_front(false, true, false, covered));
        assert!(!counts_as_front(false, false, false, on_top));
        // The click has made the taskbar active, so the topmost window counts.
        assert!(counts_as_front(false, false, true, on_top));
        assert!(!counts_as_front(false, false, true, covered));
        // A minimized window comes back, whatever else is true.
        assert!(!counts_as_front(true, true, true, on_top));
    }

    #[test]
    fn second_message_of_a_click_is_ignored() {
        assert!(!repeated(None, 5, 500));
        assert!(repeated(Some(1000), 1000, 500));
        assert!(repeated(Some(1000), 1499, 500));
        assert!(!repeated(Some(1000), 1500, 500));
        // The message clock starts again from 0 after 49.7 days.
        assert!(repeated(Some(u32::MAX - 10), 20, 500));
        assert!(!repeated(Some(u32::MAX - 10), 2000, 500));
    }

    fn every_notice() -> Vec<Notice> {
        vec![
            Notice::DbRecovered(PathBuf::from(r"C:\x\history.damaged-1766700000.db")),
            Notice::DbTooNew(9),
            Notice::FolderRefused(PathBuf::from(r"C:\ProgramData\Task Control")),
            Notice::FolderMissing(PathBuf::from(r"E:\Task Control")),
            Notice::FolderRights(PathBuf::from(r"C:\ProgramData\Task Control")),
            Notice::DbOff,
            Notice::RowsDropped,
            Notice::DiskLow,
            Notice::DiskOk,
            Notice::SourceOff("net"),
            Notice::SourceOff("gpu"),
            Notice::HotkeyTaken,
            Notice::Say {
                title: "A disk needs care".into(),
                text: "Its error count has gone up.".into(),
                warning: true,
            },
            Notice::Flags(1),
            Notice::Flags(3),
            Notice::AiAsks("Claude Desktop".into()),
            Notice::Alert(Box::new(crate::recorder::NewAlert {
                id: 1,
                cause: crate::alerts::Cause::Crash,
                title: "Photo Editor crashed 3 times today".into(),
                text: "It closed by itself. What was not saved there may be lost.".into(),
                app: Some(1),
                act: Some(crate::alerts::Act::Open),
                more: 2,
            })),
        ]
    }

    #[test]
    fn every_notice_has_a_text_that_fits() {
        for notice in every_notice() {
            let (title, text) = notice_text(&notice);
            // Explorer's limits: 63 and 255 characters. Our own is far shorter.
            assert!((5..=40).contains(&title.len()), "{title}");
            assert!((20..=170).contains(&text.len()), "{text}");
            // A folder path is the one text that does not end as a sentence.
            let path = matches!(notice, Notice::FolderRefused(_));
            assert!(path || text.ends_with('.'), "{text}");
            assert!(!text.contains("  "), "{text}");
        }
        let (title, text) = notice_text(&Notice::DiskLow);
        assert_eq!(title, "Disk almost full");
        assert_eq!(text, "History is paused until there is more space.");
        let (_, text) = notice_text(&every_notice()[0]);
        assert!(text.ends_with("kept as history.damaged-1766700000.db."));
    }

    #[test]
    fn three_flags_at_once_are_one_notification() {
        let all = [Notice::Flags(1), Notice::Flags(2), Notice::Flags(3)];
        let told = |list: &[Notice], since| -> Vec<bool> {
            (0..list.len())
                .map(|i| told_together(&list[i..], since))
                .collect()
        };
        assert_eq!(told(&all, None), [true, true, false]);
        assert_eq!(told(&all, Some(TOGETHER / 2)), [true; 3]);
        assert_eq!(told(&all, Some(TOGETHER)), [true, true, false]);
        // Nothing else is held back.
        let mixed = [Notice::DiskLow, Notice::Flags(1), Notice::DiskOk];
        assert_eq!(told(&mixed, Some(TOGETHER / 2)), [false, true, false]);
        assert_eq!(told(&mixed, None), [false; 3]);
    }

    #[test]
    fn alerts_are_told_sparingly() {
        assert!(may_tell_alert(None, false) && may_tell_alert(Some(SPARING), false));
        assert!(!may_tell_alert(Some(SPARING / 2), false), "too soon");
        assert!(!may_tell_alert(None, true), "over a film or a game");
    }

    #[test]
    fn standing_notices_stay_in_the_list() {
        let mut list = every_notice();
        settle(&mut list);
        let mut expect = every_notice();
        // What is said once is gone, and the disk is fine again.
        expect.retain(|n| !matches!(n, Notice::DiskLow | Notice::DiskOk | Notice::Say { .. }));
        assert_eq!(list, expect);

        let (low, ok, off) = (Notice::DiskLow, Notice::DiskOk, Notice::SourceOff("net"));
        let mut list = vec![low.clone(), off.clone(), ok, low.clone(), off.clone()];
        settle(&mut list);
        assert_eq!(list, [off, low]);
    }

    #[test]
    fn a_long_notification_ends_with_a_sentence_or_a_word() {
        assert_eq!(within("One. Two.", 9), "One. Two.");
        assert_eq!(within("First one. And another", 15), "First one.");
        assert_eq!(within("First one. And another", 10), "First one.");
        assert_eq!(
            within("Das sind z. B. viele Apps", 16),
            "Das sind z. B.\u{2026}"
        );
        assert_eq!(within("Some words, no end", 13), "Some words\u{2026}");
        assert_eq!(within("Abcdefgh", 5), "Abcd\u{2026}");
        assert_eq!(
            within("\u{1F600}\u{1F600}\u{1F600}", 5),
            "\u{1F600}\u{2026}"
        );
        let mut all = every_notice();
        if let Some(Notice::Alert(a)) = all.last_mut() {
            a.text = "What was not saved there may be lost. ".repeat(9);
        }
        let (_, text) = notice_text(all.last().unwrap());
        assert!(text.encode_utf16().count() <= BALLOON.1, "{text}");
        assert!(text.ends_with("lost. 2 more wait in Alerts."), "{text}");
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let mut buf = [0u16; 5];
        put_text(&mut buf, "abcdef");
        assert_eq!(buf, [97, 98, 99, 100, 0]);
        // Two units, of which only one would fit.
        let mut buf = [0u16; 5];
        put_text(&mut buf, "abc\u{1F600}");
        assert_eq!(buf, [97, 98, 99, 0, 0]);
        put_text(&mut [], "a");
    }

    /// The session's end stops the recorder inside the handler, and nothing stops it again.
    #[test]
    fn stop_runs_once_at_the_end_of_the_session() {
        // On a thread of its own, which takes the quit message with it.
        thread::spawn(|| {
            let stops = Arc::new(AtomicU32::new(0));
            let count = stops.clone();
            let stop = Box::new(move || {
                count.fetch_add(1, Relaxed);
            });
            let ctl = Controller::new(Shared::new(None), None, HWND::default(), stop);
            let send = |msg, w| ctl.handle(msg, WPARAM(w), LPARAM(0)).map(|r| r.0);

            assert_eq!(send(WM_QUERYENDSESSION, 0), Some(1));
            // Cancelled: recording goes on.
            assert_eq!(send(WM_ENDSESSION, 0), Some(0));
            assert_eq!((stops.load(Relaxed), ctl.over.get()), (0, false));
            // For real, after a second question.
            assert_eq!(send(WM_QUERYENDSESSION, 0), Some(1));
            assert_eq!(send(WM_ENDSESSION, 1), Some(0));
            assert_eq!((stops.load(Relaxed), ctl.over.get()), (1, true));
            // Whatever still comes, and the call after the loop.
            assert_eq!(send(WM_ENDSESSION, 1), None);
            assert_eq!(send(WM_HOTKEY, 0), None);
            ctl.shut_down();
            assert_eq!(stops.load(Relaxed), 1);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn sleep_wake_and_clock_reach_the_sampler() {
        let shared = Shared::new(None);
        let (tx, cmds) = channel();
        shared.sampler.set(tx).unwrap();
        let ctl = Controller::new(shared, None, HWND::default(), Box::new(|| {}));
        let events = [
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC), // without a sleep before it
            (WM_POWERBROADCAST, PBT_APMSUSPEND),
            (WM_POWERBROADCAST, PBT_APMSUSPEND),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
            (WM_TIMECHANGE, 0),
        ];
        for (msg, w) in events {
            ctl.handle(msg, WPARAM(w as usize), LPARAM(0)).unwrap();
        }
        let got: Vec<_> = cmds.try_iter().collect();
        use SamplerCmd::{ClockChanged, Resume, Suspend};
        assert_eq!(got, [Suspend, Resume, ClockChanged]);
    }

    /// When the suspend message has been handled, the rows are in the file.
    #[test]
    fn suspend_waits_for_the_flush() {
        let dir = test_dir("suspend");
        let shared = Shared::new(Some(dir.clone()));
        let (tx, writer) = spawn_writer(shared.clone());
        let ask = || tx.send(WriterMsg::Query(Query::Bounds, 1)).unwrap();
        ask();
        until(|| match lock(&shared.replies).pop() {
            Some((_, recorder::Reply::Bounds(_))) => true,
            Some(_) => {
                ask(); // the file is still being opened
                false
            }
            None => false,
        });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        for t in 0..3 {
            let row = Row {
                t: now.as_secs() as i64 - 30 + t,
                ..Default::default()
            };
            tx.send(WriterMsg::Row(row)).unwrap();
        }
        let ctl = Controller::new(shared.clone(), None, HWND::default(), Box::new(|| {}));
        ctl.suspend();
        let info = crate::app::info(&dir.join("history.db")).unwrap();
        assert!(info.contains("s1 rows 3"), "{info}");
        assert!(lock(&shared.replies).is_empty());

        // A writer that is gone does not hold up the sleep.
        tx.send(WriterMsg::Stop).unwrap();
        writer.join().unwrap();
        ctl.resume();
        let begun = Instant::now();
        ctl.suspend();
        assert!(begun.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn answers_for_a_closed_window_are_dropped() {
        let shared = Shared::new(None);
        lock(&shared.replies).push((7, recorder::Reply::Failed));
        lock(&shared.replies).push((FLUSHED, recorder::Reply::Failed));
        let ctl = Controller::new(shared.clone(), None, HWND::default(), Box::new(|| {}));
        ctl.handle(WM_QUERY_DONE, WPARAM(0), LPARAM(0)).unwrap();
        assert!(lock(&shared.replies).is_empty());
    }

    /// Fails after a change of the version in `Cargo.toml`: run `tools\app-res.ps1`.
    #[test]
    fn program_file_shows_this_version() {
        let version = env!("CARGO_PKG_VERSION");
        let numbers = format!("{},0", version.replace('.', ","));
        let rc = include_str!("../../assets/app.rc");
        assert!(rc.contains(&format!("#define VERSION_NUMBERS {numbers}")));
        assert!(rc.contains(&format!("#define VERSION_TEXT \"{version}\"")));
        // The compiled file is what the program gets.
        let text: Vec<u8> = format!("ProductVersion\0{version}\0")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let res = include_bytes!("../../assets/app.res");
        assert!(res.windows(text.len()).any(|w| w == text));
    }

    #[test]
    fn icon_is_a_white_line_on_an_accent_square() {
        let pulse = icons::ICONS.iter().find(|i| i.0 == "pulse").unwrap();
        let line = &icons::parse(pulse.1).unwrap().paths[0];
        assert!(line
            .segs
            .iter()
            .all(|s| matches!(s, Seg::Move(..) | Seg::Line(..) | Seg::Cubic(..))));
        for px in [16, 20, 24, 32, 48] {
            let bgra = icon_pixels(px, 0xFF0B_7A7C);
            assert_eq!(bgra.len(), px * px * 4);
            let at = |x: usize, y: usize| &bgra[(y * px + x) * 4..][..4];
            // Round corners, a solid edge and body in the accent, and enough white to see.
            assert!(at(0, 0)[3] < 30, "{px}");
            assert_eq!(at(px / 2, 1), [0x7C, 0x7A, 0x0B, 255], "{px}");
            assert_eq!(at(1, px / 2)[3], 255, "{px}");
            let white = bgra.chunks(4).filter(|p| p[2] > 200).count();
            assert!(
                (px * px / 20..px * px / 4).contains(&white),
                "{px}: {white}"
            );
            // The line reaches into both halves.
            let columns = |r: std::ops::Range<usize>| -> usize {
                r.map(|x| (0..px).filter(|y| at(x, *y)[2] > 200).count())
                    .sum()
            };
            assert!(columns(0..px / 2) > 0 && columns(px / 2..px) > 0, "{px}");
        }
    }

    // ----- With a desktop. Run them alone: `cargo test --lib ui::tests -- --ignored --test-threads=1` -----

    #[test]
    #[ignore = "needs a desktop"]
    fn tray_icon_is_added_and_removed() {
        let shared = Shared::new(None);
        let mut ctl = HWND::default();
        let out = drive(&shared, false, |hwnd, _| {
            ctl = hwnd;
            assert!(in_tray(hwnd), "no icon");
            // Explorer says it has started, or that the scale has changed: the icon is made again.
            let msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
            send(hwnd, msg, 0);
            assert!(in_tray(hwnd), "no icon after TaskbarCreated");
            post(hwnd, WM_CLOSE);
        });
        assert_eq!(out, 1);
        assert!(!in_tray(ctl), "the icon was left behind");
    }

    #[test]
    fn a_click_on_a_notification_opens_the_window() {
        let shared = Shared::new(None);
        // It is not run, so there is no icon.
        let ctl = Controller::new(shared, None, HWND::default(), Box::new(|| ()));
        assert!(!ctl.tray.leads_to_alerts() && ctl.main().is_none());
        ctl.tray_event(NIN_BALLOONUSERCLICK, WPARAM(0));
        Window::close(ctl.main().expect("a window"));
        ctl.tray.stop();
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn window_gets_ticks_and_close_ends_the_loop() {
        let shared = Shared::new(None);
        let out = drive(&shared, false, |hwnd, show| {
            post(hwnd, WM_TICK); // no window yet: goes nowhere
            unsafe { SetEvent(show) }.unwrap();
            let main = stand_in(&shared);
            for _ in 0..3 {
                shared.post(WM_TICK);
            }
            until(|| ticks(main) == 3);
            // The window closes itself. The handle is forgotten, and ticks go nowhere again.
            post(main, WM_CLOSE);
            until(|| !unsafe { IsWindow(Some(main)) }.as_bool());
            post(hwnd, WM_TICK);
            // It opens again, and Exit closes it.
            shared.dev_gen.store(0, Relaxed);
            unsafe { SetEvent(show) }.unwrap();
            stand_in(&shared);
            shared.post(WM_TICK);
            until(|| ticks(stand_in(&shared)) == 1);
            post(hwnd, WM_CLOSE);
        });
        assert_eq!(out, 1);
        let main = HWND(shared.dev_gen.load(Relaxed) as usize as _);
        assert!(!unsafe { IsWindow(Some(main)) }.as_bool());
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn end_of_session_ends_the_loop_after_the_stop() {
        let shared = Shared::new(None);
        let out = drive(&shared, false, |hwnd, show| {
            unsafe { SetEvent(show) }.unwrap();
            let main = stand_in(&shared);
            assert_eq!(send(hwnd, WM_QUERYENDSESSION, 0), 1);
            send(hwnd, WM_ENDSESSION, 0);
            assert!(in_tray(hwnd) && unsafe { IsWindow(Some(main)) }.as_bool());
            send(hwnd, WM_ENDSESSION, 1);
            // All done by the time the handler has returned.
            assert!(!in_tray(hwnd) && !unsafe { IsWindow(Some(main)) }.as_bool());
        });
        assert_eq!(out, 1);
    }

    /// Shows a few real notifications for some seconds.
    #[test]
    #[ignore = "needs a desktop"]
    fn failed_open_is_told_and_the_loop_goes_on() {
        let shared = Shared::new(None);
        let out = drive(&shared, true, |hwnd, show| {
            for _ in 0..3 {
                unsafe { SetEvent(show) }.unwrap();
                sleep(Duration::from_millis(100));
                send(hwnd, WM_NULL, 0);
            }
            assert_eq!(shared.dev_gen.load(Relaxed), 0);
            // Notices are shown and stay in the list while they hold.
            shared.notify(Notice::DiskLow);
            shared.notify(Notice::DiskOk);
            shared.notify(Notice::SourceOff("net"));
            until(|| lock(&shared.notices).len() == 1);
            assert!(in_tray(hwnd));
            post(hwnd, WM_CLOSE);
        });
        assert_eq!(out, 1);
        assert_eq!(*lock(&shared.notices), [Notice::SourceOff("net")]);
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn nothing_is_left_after_a_run() {
        let cycle = || {
            let shared = Shared::new(None);
            drive(&shared, false, |hwnd, show| {
                unsafe { SetEvent(show) }.unwrap();
                stand_in(&shared);
                post(hwnd, WM_CLOSE);
            });
        };
        cycle(); // window classes and what Windows loads once
        let before = gui_objects();
        (0..10).for_each(|_| cycle());
        assert_eq!(gui_objects(), before, "GDI and USER objects");

        for i in 0..100 {
            drop(make_icon(16 + i % 48).unwrap());
        }
        assert_eq!(gui_objects(), before, "after 100 icons");
        let kept: Vec<_> = (0..5).map(|_| make_icon(16).unwrap()).collect();
        assert_ne!(gui_objects(), before, "the counters see icons");
        drop(kept);
    }

    /// Memory with the tray icon, the recorder and no window. Without admin rights there is no
    /// kernel trace. Run it alone, in a release build:
    /// `cargo test --release --lib measure_tray -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement, half a minute"]
    fn measure_tray_only() {
        let dir = test_dir("tray-memory");
        let shared = Shared::new(Some(dir.clone()));
        let threads = recorder::start(shared.clone());
        drive(&shared, false, |hwnd, _| {
            sleep(Duration::from_secs(30));
            let (m, gui) = (memory(), gui_objects());
            println!(
                "private {:.1} MB, private working set {:.1} MB, GDI and USER objects {gui:?}",
                mb(m.private),
                mb(m.private_ws)
            );
            post(hwnd, WM_CLOSE);
        });
        threads.stop();
        let _ = std::fs::remove_dir_all(dir);
    }
}
