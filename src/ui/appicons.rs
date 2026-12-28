//! The icons of apps, in one cache for all screens: `Ui::icons`. A2.
//!
//! A screen calls `draw` and nothing else. What is missing is loaded after the frame by a thread
//! of its own, because a file can take long to answer, and the window draws again when it is there.
//! The thread gets no reference to the window, nobody waits for it, and it ends when there is
//! nothing left to load.

use std::collections::HashMap;
use std::mem::take;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::apps;
use crate::recorder::{lock, Shared};
use crate::ui::gfx::{Gfx, Rect};
use crate::ui::kit::rect;
use crate::ui::theme::Theme;
use crate::ui::WM_QUERY_DONE;

/// Side of an app icon in DIPs, everywhere: only one size of each app is kept.
pub const ICON: f32 = 20.0;
/// Most icons kept, 1.6 KB each at 100% scale.
const MAX_ICONS: usize = 128;
/// Threads, when files do not answer. Otherwise there is one.
const MAX_LOADERS: usize = 4;

struct Icon {
    /// Side in pixels.
    px: u32,
    /// `None` for a file without an icon.
    bgra: Option<Vec<u8>>,
    /// Number of the last frame that needed it.
    used: u64,
}

/// What the window and the threads pass on to each other.
#[derive(Default)]
struct Jobs {
    /// App, path and side in pixels of the icons to load, the last one first.
    want: Vec<(u32, String, u32)>,
    /// Apps whose icon is being loaded.
    busy: Vec<u32>,
    loaders: usize,
    done: Vec<(u32, u32, Option<Vec<u8>>)>,
    /// When a thread last took an icon to load.
    taken: Option<Instant>,
    /// The window is gone.
    closed: bool,
}

#[derive(Default)]
pub struct AppIcons {
    icons: HashMap<u32, Icon>,
    frame: u64,
    /// Missing in this frame.
    missing: Vec<(u32, String, u32)>,
    jobs: Arc<Mutex<Jobs>>,
}

impl Drop for AppIcons {
    fn drop(&mut self) {
        let mut jobs = lock(&self.jobs);
        jobs.closed = true;
        jobs.want = Vec::new();
        jobs.done = Vec::new();
    }
}

impl AppIcons {
    /// Draws the icon of `app`, whose file is `path`, at `r`, which is `ICON` wide and high.
    /// Until it is loaded, and for a file without one, that is a plain window.
    pub fn draw(&mut self, g: &mut Gfx, app: u32, path: &str, r: Rect, t: &Theme) {
        let px = (ICON * g.scale()).round() as u32;
        let icon = self.icons.get_mut(&app).map(|icon| {
            icon.used = self.frame;
            &*icon
        });
        if icon.is_none_or(|i| i.px != px) && self.missing.iter().all(|m| m.0 != app) {
            self.missing.push((app, path.to_string(), px));
        }
        match icon.and_then(|i| Some((i.px, i.bgra.as_ref()?))) {
            Some((px, bgra)) => g.bitmap(app, bgra, px, r),
            None => {
                let gray = t.text_secondary;
                let frame = rect(r.x + 1.5, r.y + 3.5, 17.0, 13.0);
                g.rrect(frame, 3.0, None, Some((gray, 1.0)));
                let y = r.y + 7.5;
                g.line((r.x + 2.0, y), (r.x + 18.0, y), gray, 1.0, false);
            }
        }
    }

    /// Before a frame.
    pub fn begin(&mut self) {
        self.frame += 1;
        self.missing.clear();
    }

    /// After a frame: has what was missing loaded, from the top down, instead of what was asked
    /// for before.
    pub fn load(&mut self, shared: &Arc<Shared>) {
        // None from the disk while the PC is overloaded, unless the user wants them. The first frame
        // after that asks again.
        if self.missing.is_empty() || shared.steady.waits() {
            return;
        }
        let mut jobs = lock(&self.jobs);
        jobs.want = take(&mut self.missing);
        jobs.want.reverse(); // the last one is loaded first
        let Jobs {
            want, busy, done, ..
        } = &mut *jobs;
        want.retain(|w| !busy.contains(&w.0) && done.iter().all(|d| (d.0, d.1) != (w.0, w.2)));
        // One thread is enough unless a file does not answer.
        let stuck = || (jobs.taken).is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        let n = jobs.loaders;
        if jobs.want.is_empty() || n >= MAX_LOADERS || n > 0 && !stuck() {
            return;
        }
        jobs.loaders += 1;
        drop(jobs);
        let (jobs, shared) = (self.jobs.clone(), shared.clone());
        let run = move || load(&jobs, &shared, apps::icon_bgra);
        let thread = thread::Builder::new().name("icons".into());
        if thread.spawn(run).is_err() {
            lock(&self.jobs).loaders -= 1; // the next frame tries again
        }
    }

    /// Takes what the threads have loaded. True when something is new.
    pub fn take(&mut self) -> bool {
        let done = take(&mut lock(&self.jobs).done);
        let new = !done.is_empty();
        for (app, px, bgra) in done {
            self.put(app, px, bgra);
        }
        new
    }

    /// Keeps all icons a picture may need, however many.
    #[cfg(test)]
    pub fn fill(&mut self, app: u32, px: u32, bgra: Option<Vec<u8>>) {
        self.icons.insert(app, Icon { px, bgra, used: 0 });
    }

    /// Keeps an icon, in place of the one that was not used for the longest time.
    fn put(&mut self, app: u32, px: u32, bgra: Option<Vec<u8>>) {
        while self.icons.len() >= MAX_ICONS && !self.icons.contains_key(&app) {
            let oldest = self.icons.iter().min_by_key(|i| i.1.used);
            let Some(oldest) = oldest.map(|i| *i.0) else {
                break;
            };
            self.icons.remove(&oldest);
        }
        let used = self.frame;
        self.icons.insert(app, Icon { px, bgra, used });
    }
}

/// Loads icons until none is wanted.
fn load(jobs: &Mutex<Jobs>, shared: &Shared, load: fn(&str, u32) -> Option<Vec<u8>>) {
    loop {
        let (app, path, px) = {
            let mut jobs = lock(jobs);
            let Some(job) = jobs.want.pop() else {
                jobs.loaders -= 1;
                return;
            };
            jobs.busy.push(job.0);
            jobs.taken = Some(Instant::now());
            job
        };
        let icon = load(&path, px);
        let mut jobs = lock(jobs);
        jobs.busy.retain(|b| *b != app);
        if jobs.closed {
            continue; // nothing is wanted any more
        }
        jobs.done.push((app, px, icon));
        // Otherwise the window has been told and has not looked yet.
        if jobs.done.len() == 1 {
            shared.post(WM_QUERY_DONE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_loaded_apart_and_dropped_with_the_window() {
        let shared = Shared::new(None);
        let jobs = Mutex::new(Jobs {
            want: vec![(1, "a".into(), 2), (2, "none".into(), 2)],
            loaders: 1,
            ..Jobs::default()
        });
        fn read(path: &str, px: u32) -> Option<Vec<u8>> {
            (path != "none").then(|| vec![7; (px * px * 4) as usize])
        }
        load(&jobs, &shared, read);
        let mut all = AppIcons::default();
        all.jobs = Arc::new(jobs);
        assert!(all.take());
        assert!(!all.take());
        assert_eq!(all.icons[&1].bgra.as_ref().unwrap().len(), 16);
        assert!(all.icons[&2].bgra.is_none());
        assert_eq!(lock(&all.jobs).loaders, 0);
        // There are never more than a fixed number, and the oldest go first.
        all.begin();
        lock(&all.jobs).done = (10..10 + MAX_ICONS as u32).map(|i| (i, 2, None)).collect();
        assert!(all.take());
        assert_eq!(all.icons.len(), MAX_ICONS);
        assert!(!all.icons.contains_key(&1));
        // A thread that comes back after the window is gone keeps nothing.
        let jobs = all.jobs.clone();
        *lock(&jobs) = Jobs {
            want: vec![(1, "a".into(), 2)],
            busy: vec![3],
            loaders: MAX_LOADERS,
            ..Jobs::default()
        };
        all.missing = vec![(3, "c".into(), 2), (4, "d".into(), 2)];
        all.load(&shared);
        assert_eq!(
            lock(&jobs).want,
            [(4, "d".to_string(), 2)],
            "3 is on its way"
        );
        drop(all);
        load(&jobs, &shared, read);
        let jobs = Arc::into_inner(jobs).unwrap().into_inner().unwrap();
        assert!(jobs.want.is_empty() && jobs.done.is_empty() && jobs.closed);
    }
}
