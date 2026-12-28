//! Which row of the table a process is in: that of the app it came from.
//!
//! A process is in the row of its parent, and so on upwards. A row of its own begins below what
//! starts everything, such as Explorer and the services, and at a program with a window that is
//! another app than its parent: a game is not the shop that has started it. A parent that has
//! ended is still in `Live::gone`, so that nothing moves when it ends.
//!
//! Only the table groups. `members` gives `actions.rs` the same answer, from what runs then.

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

/// Whether what this app starts is not a part of it.
pub fn starts_all(meta: &AppMeta) -> bool {
    // The kernel has no file.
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

/// Where each of `procs` is. `apart` says of a process and its parent whether a row begins there.
pub fn places(
    procs: &[ProcNow],
    gone: &[ProcNow],
    apart: impl Fn(&ProcNow, &ProcNow) -> bool,
) -> Vec<Place> {
    let mut all = procs.to_vec();
    all.extend_from_slice(gone);
    let up: Vec<Option<usize>> = (links(&all).0.iter().enumerate())
        .map(|(i, up)| up.filter(|&j| !apart(&all[i], &all[j])))
        .collect();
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

/// `apart` for what runs now. `starters` are the apps that start everything, and `windows` the
/// processes with a window.
pub fn rule<'a>(
    grouped: bool,
    starters: &'a HashSet<u32>,
    windows: &'a HashSet<u32>,
) -> impl Fn(&ProcNow, &ProcNow) -> bool + 'a {
    let own = std::process::id();
    move |p, parent| {
        let other = p.app != parent.app;
        let begins =
            parent.key.pid == own || starters.contains(&parent.app) || windows.contains(&p.key.pid);
        other && (begins || !grouped)
    }
}

/// The processes in the row of `app` now, each with its own app, parents first.
pub fn members(shared: &Shared, app: u32) -> Vec<(ProcKey, u32)> {
    let (procs, gone) = {
        let live = lock(&shared.live);
        (live.proc_now.clone(), live.gone.clone())
    };
    let windows: HashSet<u32> = lock(&shared.windows).keys().copied().collect();
    let starters: HashSet<u32> = {
        let reg = lock(&shared.apps);
        let apps: HashSet<u32> = procs.iter().chain(&gone).map(|p| p.app).collect();
        let starts = |a: &u32| reg.meta(*a).is_some_and(starts_all);
        apps.into_iter().filter(starts).collect()
    };
    let places = places(&procs, &gone, rule(grouped(shared), &starters, &windows));
    let mine: Vec<usize> = (0..procs.len()).filter(|&i| places[i].top == app).collect();
    let tree = tree(&mine, &places);
    tree.iter()
        .map(|&(i, _)| (procs[i].key, procs[i].app))
        .collect()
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
