//! The tray icon and its notifications, on a thread of their own.
//!
//! Every call goes to Explorer and waits for its answer, for seconds when it hangs, which it does
//! together with the rest of the PC. The window and "End" must not wait for that. Clicks on the icon
//! still come to the controller window: see `ui::Controller`.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP,
    NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETFOCUS, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICONDATAW_0, NOTIFYICON_VERSION_4,
    NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};

use super::{
    icon_px, make_icon, may_tell_alert, notice_text, put_text, settle, to_alerts, told_together,
    within, BALLOON, ID, WM_TRAY,
};
use crate::recorder::{join_within, lock, Notice, Shared};

/// At logon Explorer may not be ready for the icon. After a minute of tries only `TaskbarCreated` is
/// waited for, which Explorer sends when its taskbar starts.
const TRIES: u32 = 30;
const RETRY: Duration = Duration::from_secs(2);
/// How long the end of the program waits for the icon to be gone. If it stays, Explorer takes it
/// away as soon as the pointer is over it.
const LAST: Duration = Duration::from_millis(500);

pub enum Job {
    /// Adds the icon, or makes it again in the size for the taskbar's present scale.
    Icon { paused: bool },
    /// `Shared::notices` has a new entry.
    Notices,
    /// What waits in Alerts, which the window has not told the user.
    OfAlerts(Vec<Notice>),
    /// The keyboard goes back to the tray.
    Focus,
    /// Takes the icon away and ends the thread.
    Stop,
}

pub struct Tray {
    tx: Sender<Job>,
    /// The notification shown last leads to Alerts.
    alerts: Arc<AtomicBool>,
    thread: std::cell::Cell<Option<std::thread::JoinHandle<()>>>,
}

impl Tray {
    /// `hwnd` gets the clicks.
    pub fn start(shared: Arc<Shared>, hwnd: HWND) -> Tray {
        let (tx, jobs) = channel();
        let last = Arc::new(AtomicBool::new(false));
        let alerts = last.clone();
        let hwnd = hwnd.0 as isize;
        let run = move || {
            Icon {
                shared,
                hwnd: HWND(hwnd as _),
                paused: false,
                shown: false,
                tries: 0,
                seen: 0,
                new: Vec::new(),
                told: None,
                told_alert: None,
                last,
            }
            .run(&jobs)
        };
        let thread = std::thread::Builder::new().name("tray".into()).spawn(run);
        Tray {
            tx,
            alerts,
            thread: std::cell::Cell::new(thread.ok()),
        }
    }

    /// A click on the notification shown last leads to Alerts.
    pub fn leads_to_alerts(&self) -> bool {
        self.alerts.load(Relaxed)
    }

    pub fn send(&self, job: Job) {
        let _ = self.tx.send(job);
    }

    /// Takes the icon away, if Explorer answers in time.
    pub fn stop(&self) {
        self.send(Job::Stop);
        if let Some(thread) = self.thread.take() {
            join_within(thread, LAST);
        }
    }
}

/// A film, a game or a talk fills the screen.
fn full_screen() -> bool {
    let full = [
        QUNS_BUSY,
        QUNS_RUNNING_D3D_FULL_SCREEN,
        QUNS_PRESENTATION_MODE,
    ];
    // SAFETY: plain call.
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|now| full.contains(&now))
}

struct Icon {
    shared: Arc<Shared>,
    hwnd: HWND,
    paused: bool,
    shown: bool,
    /// Tries left to add it.
    tries: u32,
    /// How many entries of `Shared::notices` have been shown, without those that lead to
    /// Alerts: the controller takes these out at any time.
    seen: usize,
    /// Those that have not been shown, and when the last one of the AI and of our own was.
    new: Vec<Notice>,
    told: Option<Instant>,
    told_alert: Option<Instant>,
    last: Arc<AtomicBool>,
}

impl Icon {
    fn run(mut self, jobs: &Receiver<Job>) {
        loop {
            let job = match self.tries {
                0 => jobs.recv().map_err(|_| RecvTimeoutError::Disconnected),
                _ => jobs.recv_timeout(RETRY),
            };
            match job {
                Ok(Job::Icon { paused }) => {
                    self.paused = paused;
                    self.tries = TRIES;
                    self.add();
                }
                Err(RecvTimeoutError::Timeout) => self.add(),
                Ok(Job::Notices) => self.notices(),
                Ok(Job::OfAlerts(new)) => {
                    self.new.extend(new);
                    self.notices();
                }
                Ok(Job::Focus) => {
                    self.call(NIM_SETFOCUS, &self.data(NOTIFY_ICON_DATA_FLAGS(0)));
                }
                Ok(Job::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    self.call(NIM_DELETE, &self.data(NOTIFY_ICON_DATA_FLAGS(0)));
                    return;
                }
            }
        }
    }

    fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ID,
            uFlags: flags,
            Anonymous: NOTIFYICONDATAW_0 {
                uVersion: NOTIFYICON_VERSION_4,
            },
            ..Default::default()
        }
    }

    fn call(&self, action: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
        // SAFETY: the struct knows its size and lives through the call.
        unsafe { Shell_NotifyIconW(action, data) }.as_bool()
    }

    fn add(&mut self) {
        // Explorer makes its own copy of the icon, so ours goes when this statement ends.
        self.shown = make_icon(icon_px()).is_ok_and(|icon| {
            let mut data = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
            data.uCallbackMessage = WM_TRAY;
            data.hIcon = *icon;
            let tip = match self.paused {
                true => t!("Task Control - Paused"), // lang: max 127
                false => "Task Control",
            };
            put_text(&mut data.szTip, tip);
            // Adding fails if the icon is there: after a change of scale, or when Explorer was
            // too slow to answer an earlier try.
            (self.call(NIM_ADD, &data) || self.call(NIM_MODIFY, &data))
                && self.call(NIM_SETVERSION, &data)
        });
        self.tries = match self.shown {
            true => 0,
            false => self.tries.saturating_sub(1),
        };
        self.notices();
    }

    /// Shows the entries of `Shared::notices` that have not been shown yet. Those that cannot be
    /// shown now, because Explorer does not run, are tried again when the icon is back.
    fn notices(&mut self) {
        if !self.shown {
            return;
        }
        loop {
            let next = {
                let list = lock(&self.shared.notices);
                let mut others = list.iter().filter(|n| !to_alerts(n));
                others.nth(self.seen).cloned()
            };
            let Some(notice) = next else { break };
            let (title, text) = notice_text(&notice);
            let warning = match notice {
                Notice::DiskOk => false,
                Notice::Say { warning, .. } => warning,
                _ => true,
            };
            if !self.balloon(title, &text, warning) {
                break;
            }
            self.last.store(false, Relaxed);
            self.told = None;
            self.seen += 1;
        }
        let count = |list: &[Notice]| list.iter().filter(|n| !to_alerts(n)).count();
        let mut list = lock(&self.shared.notices);
        if self.seen == count(&list) {
            settle(&mut list);
            self.seen = count(&list);
        }
        drop(list);
        while let Some(notice) = self.new.first() {
            let own = matches!(notice, Notice::Alert(_));
            let since = |at: Option<Instant>| at.map(|at| at.elapsed());
            let show = match own {
                true => may_tell_alert(since(self.told_alert), full_screen()),
                false => !told_together(&self.new, since(self.told)),
            };
            if show {
                let (title, text) = notice_text(notice);
                if !self.balloon(title, &text, false) {
                    break;
                }
                self.last.store(true, Relaxed);
                match own {
                    true => self.told_alert = Some(Instant::now()),
                    false => self.told = Some(Instant::now()),
                }
            }
            self.new.remove(0);
        }
    }

    fn balloon(&self, title: &str, text: &str, warning: bool) -> bool {
        let mut data = self.data(NIF_INFO | NIF_SHOWTIP);
        put_text(&mut data.szInfoTitle, &within(title, BALLOON.0));
        put_text(&mut data.szInfo, &within(text, BALLOON.1));
        let icon = if warning { NIIF_WARNING } else { NIIF_INFO };
        data.dwInfoFlags = icon | NIIF_RESPECT_QUIET_TIME;
        self.call(NIM_MODIFY, &data)
    }
}
