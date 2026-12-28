//! Which row of the table a process is in: that of the app it came from.
//!
//! A process is in the row of its parent, and so on upwards. A row of its own begins below what
//! starts everything, such as Explorer and the services, and at another app than its parent that
//! has a window, or is an app of its own by `Rule::is_own`: a game is not the shop that has started
//! it, and the shop is not the launcher. A parent that has ended is still in `Live::gone`, so that
//! nothing moves when it ends.
//!
//! Only the table groups. `members` gives `actions.rs` the same answer, from what runs then, and
//! `apart` the lists of the processes of one app.

use std::collections::{HashMap, HashSet};

use crate::apps::{self, AppMeta};
use crate::model::{links, ProcKey, ProcNow};
use crate::recorder::{lock, Shared};

/// Setting: "0" once every app is to be a row of its own.
pub const GROUP_KEY: &str = "process_group";

/// Programs of Windows that start those of everybody. `svchost` is the Task Scheduler too.
const STARTERS: [&str; 22] = [
    "csrss",
    "dllhost",
    "explorer",
    "lsass",
    "openwith",
    "runtimebroker",
    "searchapp",
    "searchhost",
    "services",
    "shellexperiencehost",
    "shellhost",
    "sihost",
    "smss",
    "startmenuexperiencehost",
    "svchost",
    "taskeng",
    "taskhostw",
    "userinit",
    "wininit",
    "winlogon",
    "wmiprvse",
    "wudfhost",
];

/// What the rows need to know of an app.
#[derive(Clone, Default, Debug)]
pub struct Kin {
    /// What it starts is not a part of it.
    pub starts_all: bool,
    /// It can be an app of its own: made to show windows, and not only to run or show what others
    /// give it.
    own: bool,
    /// Windows brings it along, so it says nothing about who belongs together.
    windows: bool,
    path: String,
    maker: String,
}

impl Kin {
    pub fn of(meta: &AppMeta) -> Kin {
        let windows = apps::under(&meta.path, apps::windows_dir());
        let file = meta.path.rsplit_once('\\').map(|f| f.1);
        // The browser inside other apps.
        let shows = |f: &str| f.eq_ignore_ascii_case("msedgewebview2.exe");
        let own = file.is_some_and(|f| !shows(f)) && !apps::runs_others(&meta.path);
        Kin {
            starts_all: starts_all(meta),
            own: meta.gui && own && !windows,
            windows,
            path: meta.path.clone(),
            maker: meta.publisher.to_lowercase(),
        }
    }

    /// In the folder of the other.
    fn below(&self, other: &Kin) -> bool {
        let dir = other.path.rsplit_once('\\').map_or("", |f| f.0);
        apps::under(&self.path, dir)
    }

    fn same_maker(&self, other: &Kin) -> bool {
        !self.maker.is_empty() && self.maker == other.maker
    }

    fn belongs(&self, to: &Kin) -> bool {
        self.same_maker(to) || self.below(to) || to.below(self)
    }

    /// Some apps show their window by another program of theirs, as Steam does. The folder of Steam
    /// has its games too, some of them from the same maker.
    fn is_window_of(&self, parent: &Kin) -> bool {
        let game = self.path.to_lowercase().contains(r"\steamapps\common\");
        self.same_maker(parent) && self.below(parent) && !game
    }
}

/// Whether what this app starts is not a part of it.
pub fn starts_all(meta: &AppMeta) -> bool {
    // The kernel has no file. These are names of Windows.
    // lang: no
    let Some((_, file)) = meta.path.rsplit_once('\\') else {
        return ["System", "Registry", "Secure System"].contains(&meta.path.as_str());
    };
    let stem = file.rsplit_once('.').map_or(file, |f| f.0).to_lowercase();
    STARTERS.contains(&&*stem) && apps::under(&meta.path, apps::windows_dir())
}

pub fn grouped(shared: &Shared) -> bool {
    lock(&shared.settings)
        .get(GROUP_KEY)
        .is_none_or(|v| v != "0")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Place {
    /// The app whose row it is.
    pub top: u32,
    /// The next one above it that runs and is in this row too, as an index into `procs`.
    pub above: Option<usize>,
}

/// Where a row begins.
pub struct Rule<'a> {
    pub grouped: bool,
    /// Processes with a window.
    pub windows: &'a HashSet<u32>,
    pub kin: &'a dyn Fn(u32) -> Option<&'a Kin>,
}

impl Rule<'_> {
    /// The parent of each if both are in one row.
    fn up(&self, all: &[ProcNow], running: usize) -> Vec<Option<usize>> {
        let parents = links(all).0;
        let mut shown: Vec<bool> = (all.iter().enumerate())
            .map(|(i, p)| i < running && self.windows.contains(&p.key.pid))
            .collect();
        // Many programs start themselves once more, and only that copy has the window.
        for i in 0..running {
            let mut at = i;
            while let (true, Some(j)) = (shown[at], parents[at]) {
                if all[j].app != all[i].app || shown[j] {
                    break;
                }
                shown[j] = true;
                at = j;
            }
        }
        let us = std::process::id();
        let apart = |i: usize, j: usize| {
            let (p, parent) = (&all[i], &all[j]);
            let above = (self.kin)(parent.app);
            let starts = || above.is_some_and(|k| k.starts_all);
            let part = || {
                let me = (self.kin)(p.app).zip(above);
                me.is_some_and(|(me, above)| me.is_window_of(above))
            };
            let begins = || {
                !self.grouped
                    || shown[i] && !part()
                    || parent.key.pid == us
                    || starts()
                    || self.is_own(all, &parents, i)
            };
            p.app != parent.app && begins()
        };
        (parents.iter().enumerate())
            .map(|(i, up)| up.filter(|&j| !apart(i, j)))
            .collect()
    }

    /// Whether this is a program of its own that belongs to nothing above it. One in the tray has
    /// no window, and is no less an app than one that has.
    fn is_own(&self, all: &[ProcNow], parents: &[Option<usize>], i: usize) -> bool {
        let Some(me) = (self.kin)(all[i].app).filter(|k| k.own) else {
            return false;
        };
        std::iter::successors(parents[i], |&j| parents[j])
            .take(all.len()) // two could be the parent of each other
            .filter_map(|j| (self.kin)(all[j].app))
            .take_while(|k| !k.starts_all)
            .all(|k| k.windows || !me.belongs(k))
    }
}

/// Where each of `procs` is. `gone` are parents that have ended.
pub fn places(procs: &[ProcNow], gone: &[ProcNow], rule: &Rule) -> Vec<Place> {
    let mut all = procs.to_vec();
    all.extend_from_slice(gone);
    let up = rule.up(&all, procs.len());
    let mut tops: Vec<Option<u32>> = vec![None; all.len()];
    let mut on_way = vec![false; all.len()];
    let mut way = Vec::new();
    for i in 0..procs.len() {
        let mut at = i;
        let top = loop {
            if let Some(top) = tops[at] {
                break top;
            }
            // With equal start times two could be the parent of each other.
            if std::mem::replace(&mut on_way[at], true) {
                break all[at].app;
            }
            way.push(at);
            match up[at] {
                Some(next) => at = next,
                None => break all[at].app,
            }
        };
        for i in way.drain(..) {
            tops[i] = Some(top);
        }
    }
    let above = |i: usize| {
        let mut chain = std::iter::successors(up[i], |&j| up[j]);
        // What has ended is skipped, however many there are.
        let next = chain.by_ref().take(all.len()).find(|&j| j < procs.len());
        next.filter(|&j| j != i)
    };
    (0..procs.len())
        .map(|i| Place {
            top: tops[i].unwrap_or(procs[i].app),
            above: above(i),
        })
        .collect()
}

/// The processes in the row of `app` now, each with its own app, parents first.
pub fn members(shared: &Shared, app: u32) -> Vec<(ProcKey, u32)> {
    let (procs, gone) = {
        let live = lock(&shared.live);
        (live.proc_now.clone(), live.gone.clone())
    };
    let all = procs.iter().chain(&gone);
    let places = with_rule(shared, all, grouped(shared), |r| places(&procs, &gone, r));
    let mine: Vec<usize> = (0..procs.len()).filter(|&i| places[i].top == app).collect();
    let tree = tree(&mine, &places);
    tree.iter()
        .map(|&(i, _)| (procs[i].key, procs[i].app))
        .collect()
}

/// Of each process whether it has a parent and is not a part of that, however the table is set.
pub fn apart(shared: &Shared, procs: &[ProcNow]) -> Vec<bool> {
    let up = with_rule(shared, procs.iter(), true, |r| r.up(procs, procs.len()));
    let parents = links(procs).0;
    let both = parents.iter().zip(&up);
    both.map(|(p, up)| p.is_some() && up.is_none()).collect()
}

/// `f` with the rule for what runs now. `all`: every process it can be asked about.
fn with_rule<'a, R>(
    shared: &Shared,
    all: impl Iterator<Item = &'a ProcNow>,
    grouped: bool,
    f: impl FnOnce(&Rule) -> R,
) -> R {
    let windows: HashSet<u32> = lock(&shared.windows).keys().copied().collect();
    let kin: HashMap<u32, Kin> = {
        let apps: HashSet<u32> = all.map(|p| p.app).collect();
        let reg = lock(&shared.apps);
        let of = |a: u32| Some((a, Kin::of(reg.meta(a)?)));
        apps.into_iter().filter_map(of).collect()
    };
    f(&Rule {
        grouped,
        windows: &windows,
        kin: &|app| kin.get(&app),
    })
}

/// `mine` with each below what has started it, and how deep. Neighbors keep their order.
pub fn tree(mine: &[usize], places: &[Place]) -> Vec<(usize, u8)> {
    let mut below: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for &i in mine {
        below.entry(places[i].above).or_default().push(i);
    }
    let mut out = Vec::with_capacity(mine.len());
    let mut todo: Vec<(usize, u8)> = Vec::new();
    let mut add = |of: Option<usize>, depth: u8, todo: &mut Vec<(usize, u8)>| {
        let next = below.remove(&of).unwrap_or_default();
        todo.extend(next.into_iter().rev().map(|i| (i, depth)));
    };
    add(None, 0, &mut todo);
    while let Some((i, depth)) = todo.pop() {
        out.push((i, depth));
        add(Some(i), depth.saturating_add(1), &mut todo);
    }
    // Two that are the parent of each other have nobody above them.
    let listed: HashSet<usize> = out.iter().map(|o| o.0).collect();
    out.extend(mine.iter().filter(|i| !listed.contains(i)).map(|&i| (i, 0)));
    out
}
