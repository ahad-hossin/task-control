//! Downloads the version that the user wants and has it install itself.
//!
//! The file goes into the folder of the program, which only administrators can change, and is
//! checked by its handle. That handle and the one of the folder stay open until the installer has
//! ended or has closed us: so what was checked is what starts.
//!
//! A kill or a power cut leaves the installed version as it is, and at most `setup::UPDATE` beside
//! it, whole or in part. Nothing ever starts that file again: `daily` deletes it, or the next
//! download, or the uninstallation. What the installer leaves is told at `setup::steps`.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use windows::core::Owned;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_NONE, FILE_SHARE_READ};

use super::fetch::{Failure, Wanted};
use super::{is_shown, offered, set, News, Now, State, Trust, BASE, TRIED};
use crate::dump;
use crate::facts::sha256;
use crate::lang;
use crate::place::{self, Progress};
use crate::recorder::{lock, Shared};
use crate::setup::{self, for_5_s, UPDATE};
use crate::ui::{WM_QUERY_DONE, WM_SETTINGS};
use crate::uninstall::Step;

type Done<T = ()> = Result<T, String>;

/// `fetch::fetch`, or what a test has instead.
pub(crate) type Fetch<'a> = &'a dyn Fn(Wanted, u64, &mut dyn Write) -> Result<(), Failure>;

/// Passes on what comes. `go_on` gets the number of bytes, and 0 while nothing comes; when it says
/// no, that ends the fetch.
pub(super) struct Gate<W, F> {
    pub to: W,
    pub go_on: F,
}

impl<W: Write, F: FnMut(u64) -> bool> Write for Gate<W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.to.write(buf)?;
        // Not `Interrupted`, after which `write_all` tries again.
        (self.go_on)(n as u64)
            .then_some(n)
            .ok_or_else(|| ErrorKind::Other.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        (self.go_on)(0)
            .then_some(())
            .ok_or_else(|| ErrorKind::Other.into())
    }
}

/// What the user reads.
pub(super) fn reason(failure: Failure) -> String {
    match failure {
        Failure::NoConnection => {
            t!("GitHub cannot be reached. Is this PC connected to the internet?").into()
        }
        Failure::NewPlace => {
            // Settings looks for the address in it.
            tf!(
                "GitHub sends downloads from a new place. Get this version by hand: {address}",
                address = BASE
            )
        }
        Failure::BadAnswer | Failure::NotFound => {
            t!("GitHub did not send the file. Try again later.").into()
        }
        Failure::TooLong => lang::get(WRONG).into(),
        Failure::NotWritten => t!("The file could not be written to the disk.").into(),
        Failure::Off | Failure::Broken => {
            t!("The part of Task Control that asks GitHub did not work.").into()
        }
    }
}

const WRONG: &str = n!("What came is not the file that we have signed, so it was deleted.");

/// Installs the version that is offered. Call it only when the user has clicked. It goes on in a
/// thread of its own, one at a time; an error says why it does not even begin.
pub fn start(shared: &Arc<Shared>) -> Done {
    let Some(run) = installs().filter(|_| is_shown(shared)) else {
        return Err(t!("Updates are off.").into());
    };
    let Some((news, Ok(()))) = offered(shared, &Trust::real()) else {
        return Err(t!("There is no new version.").into());
    };
    may_update(shared)?;
    claim(shared, Now::Loading(progress(&news)))?;
    set(shared, TRIED, String::new());
    let theirs = shared.clone();
    let run = move || finish(&theirs, run(&theirs, &news));
    let thread = std::thread::Builder::new().name("update".into()).spawn(run);
    if let Err(e) = thread {
        finish(shared, Err(e.to_string()));
    }
    Ok(())
}

type Run = Box<dyn FnOnce(&Shared, &News) -> Done + Send>;

/// `run`, in the installed copy. A test has something else instead, or nothing.
#[cfg(not(test))]
fn installs() -> Option<Run> {
    let run: Run = Box::new(|shared, news| run(shared, news, &super::fetch::fetch));
    setup::installed().then_some(run)
}

#[cfg(test)]
fn installs() -> Option<Run> {
    tests::INSTEAD.take()
}

/// Downloads and installs it, and returns only if this copy is not ended by that.
pub(crate) fn run(shared: &Shared, news: &News, fetch: Fetch) -> Done {
    let way = Way {
        hold: &|| setup::open_dir().map(|(folder, _)| folder),
        file: Path::new(UPDATE),
        fetch,
        may: &may_update,
        install: &setup::install_from,
    };
    load(shared, news, &way)
}

/// Ends the download, whose file is deleted, or a look. Too late once the installation has begun.
pub fn cancel(shared: &Shared) {
    let mut state = lock(&shared.update);
    match state.now {
        Now::Asked => state.now = Now::Idle,
        Now::Looking => state.cancel = true,
        Now::Loading(p) if !p.last => state.cancel = true,
        _ => {}
    }
}

fn progress(news: &News) -> Progress {
    Progress {
        done: 0,
        total: news.size,
        last: false,
    }
}

/// Takes the one place for a look or a download. Whoever has it gives it back with `finish`.
pub(super) fn claim(shared: &Shared, now: Now) -> Done {
    {
        let mut state = lock(&shared.update);
        if matches!(state.now, Now::Asked | Now::Looking | Now::Loading(_)) {
            return Err(t!("Task Control is busy with updates already.").into());
        }
        *state = State { now, cancel: false };
    }
    shared.post(WM_SETTINGS);
    Ok(())
}

pub(super) fn finish(shared: &Shared, done: Done) {
    {
        let mut state = lock(&shared.update);
        state.now = match done {
            Err(why) if matches!(state.now, Now::Looking) => Now::NotLooked(why),
            Err(why) if !state.cancel => Now::Failed(why),
            _ => Now::Idle,
        };
    }
    shared.post(WM_SETTINGS);
}

pub(crate) const INSTALLING: &str =
    n!("Task Control is being updated and closes for that. Try again afterwards.");

/// The new version is being installed, so nothing begins that the end of this copy would cut off. The
/// other way round `may_update` looks.
pub(crate) fn installing(shared: &Shared) -> bool {
    matches!(lock(&shared.update).now, Now::Loading(p) if p.last)
}

/// The installation ends this copy, and with it what is in the middle of something.
fn may_update(shared: &Shared) -> Done {
    place::nothing_suspended(shared)?;
    let flow = lock(&shared.uninstall);
    let done = |step: &Step| matches!(step, Step::Done(_) | Step::Failed(_));
    if flow.as_ref().is_some_and(|flow| !done(&flow.step)) {
        return Err(t!("An app is being uninstalled. Finish that first, then try again.").into());
    }
    drop(flow);
    if dump::now().is_some() {
        return Err(t!("A memory dump is being saved. Try again when it is finished.").into());
    }
    if place::now().is_some() {
        return Err(lang::get(dump::MOVING).into());
    }
    Ok(())
}

/// What tests replace.
struct Way<'a> {
    /// Checks the rights of the folder and keeps it from being renamed.
    hold: &'a dyn Fn() -> Done<Owned<HANDLE>>,
    /// In that folder.
    file: &'a Path,
    fetch: Fetch<'a>,
    may: &'a dyn Fn(&Shared) -> Done,
    /// Starts the file and waits for its end, or for ours.
    install: &'a dyn Fn(&Path) -> Done,
}

/// `news` comes from `Trust::judge`.
fn load(shared: &Shared, news: &News, way: &Way) -> Done {
    let same = |why| format!("{} {why}", t!("Nothing was changed."));
    let _folder = (way.hold)().map_err(same)?;
    let held = bring(way, news, &mut |bytes| step(shared, bytes)).and_then(|held| {
        last(shared)?;
        // Again, since the download may have taken long.
        (way.may)(shared)?;
        Ok(held)
    });
    // The installer says itself how it leaves things.
    let done = held.map_err(same).and_then(|_held| {
        // Before it, as that ends this copy.
        set(shared, TRIED, news.version.to_string());
        let done = (way.install)(way.file);
        if done.is_err() {
            set(shared, TRIED, String::new()); // `finish` says why
        }
        done
    });
    // If it stays, `daily` deletes it.
    let _ = setup::remove(way.file);
    done
}

/// The checked file. While the handle is open nobody can write to it, rename it or delete it.
fn bring(way: &Way, news: &News, go_on: &mut dyn FnMut(u64) -> bool) -> Done<File> {
    // What an earlier download has left.
    setup::remove(way.file)?;
    let failed = |e: io::Error| format!("{} {e}", reason(Failure::NotWritten));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_NONE.0)
        .open(way.file)
        .map_err(failed)?;
    let mut out = Gate { to: file, go_on };
    (way.fetch)(Wanted::Program(news.version), news.size, &mut out).map_err(reason)?;
    out.to.sync_all().map_err(failed)?;
    drop(out);
    // Windows starts no file that is open for writing. So it is opened anew, and only what this
    // handle reads counts.
    let mut held = None;
    for_5_s(|| {
        let mut open = OpenOptions::new();
        let open = open.read(true).share_mode(FILE_SHARE_READ.0);
        held = Some(open.open(way.file).map_err(|e| e.to_string())?);
        Ok(())
    })?;
    let mut held = held.ok_or(lang::get(WRONG))?;
    let size = held.metadata().map_err(|e| e.to_string())?.len();
    if size != news.size || sha256(&mut held) != Some(news.sha256) {
        return Err(lang::get(WRONG).into());
    }
    Ok(held)
}

/// So many bytes more are here. False: the user has cancelled, or the program ends.
fn step(shared: &Shared, bytes: u64) -> bool {
    let mut state = lock(&shared.update);
    let mut moved = false;
    if let Now::Loading(p) = &mut state.now {
        let percent = |p: &Progress| p.done * 100 / p.total.max(1);
        let before = percent(p);
        p.done = (p.done + bytes).min(p.total);
        moved = percent(p) != before;
    }
    let go_on = !state.cancel;
    drop(state);
    if moved {
        shared.post(WM_QUERY_DONE);
    }
    go_on && !shared.wait_stop(Duration::ZERO)
}

/// The last moment to cancel.
fn last(shared: &Shared) -> Done {
    if !step(shared, 0) {
        return Err(t!("Cancelled.").into());
    }
    let mut state = lock(&shared.update);
    if state.cancel {
        return Err(t!("Cancelled.").into());
    }
    if let Now::Loading(p) = &mut state.now {
        p.last = true;
    }
    drop(state);
    shared.post(WM_QUERY_DONE);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
