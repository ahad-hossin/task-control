//! What only a look at a process tells: its user, its rights, its command line, and whether it is
//! in efficiency mode. Asked for rows in view, once for each process, on a thread that ends then.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver};

use crate::control::{self, Glance};
use crate::model::ProcKey;
use crate::recorder::Reply;
use crate::ui::monitor::{Monitor, Part};

#[derive(Default)]
pub struct Facts {
    known: HashMap<ProcKey, Glance>,
    /// Asked before, and whether for all of it.
    asked: HashSet<(ProcKey, bool)>,
    wish: Vec<(ProcKey, bool)>,
    coming: Option<Receiver<Vec<(ProcKey, Glance)>>>,
}

impl Facts {
    /// Notes that this is wanted: `all` of it, or only what is cheap.
    pub fn want(&mut self, key: ProcKey, all: bool) {
        let known = self.asked.contains(&(key, true)) || self.asked.contains(&(key, all));
        if !known && !self.wish.contains(&(key, all)) {
            self.wish.push((key, all));
        }
    }

    pub fn get(&self, key: ProcKey) -> Option<&Glance> {
        self.known.get(&key)
    }

    /// Forgets those that have ended.
    pub fn keep(&mut self, runs: impl Fn(&ProcKey) -> bool) {
        self.known.retain(|k, _| runs(k));
        self.asked.retain(|k| runs(&k.0));
    }

    /// True when there is an answer.
    pub fn take(&mut self) -> bool {
        let Some(found) = self.coming.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return false;
        };
        self.coming = None;
        for (key, new) in found {
            let old = self.known.entry(key).or_default();
            // The cheap look knows less.
            if new.all || !old.all {
                *old = new;
            }
        }
        true
    }
}

/// Asks for what the frame just drawn wanted, one question at a time.
pub fn ask(m: &mut Monitor) {
    let f = &mut m.list.table.facts;
    if f.coming.is_some() {
        return; // the next frame wants the same again
    }
    let wish = std::mem::take(&mut f.wish);
    if wish.is_empty() {
        return;
    }
    f.asked.extend(&wish);
    let (tx, rx) = channel();
    f.coming = Some(rx);
    m.work(Part::List, move || {
        let look = |(key, all)| Some((key, control::glance(key, all)?));
        let _ = tx.send(wish.into_iter().filter_map(look).collect());
        Reply::Done
    });
}
