use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::Receiver;

use super::*;
use crate::recorder::test_dir;
use crate::single;
use crate::uninstall::{App, Flow, How, Origin};
use crate::update::Version;

const NAME: &str = "taskcontrol.update.exe";

thread_local! {
    /// What the next `start` of this thread runs. Nothing: it refuses.
    pub(super) static INSTEAD: Cell<Option<super::Run>> = const { Cell::new(None) };
}

/// The next `start` of this thread gets `file`, and an installer that ends with `done`. It waits for
/// `go`: in the middle of the download, before its last byte, and in the installer.
pub(crate) fn pretend_update(test: &str, file: Vec<u8>, go: Receiver<()>, done: Done) {
    let dir = test_dir(&format!("update-{test}"));
    INSTEAD.set(Some(Box::new(move |shared, news| {
        let next = || go.recv_timeout(Duration::from_secs(20)).is_ok();
        let fetch = |_, _, out: &mut dyn Write| {
            let (first, second) = file.split_at(file.len() / 2);
            let sent = out.write_all(first).is_ok() && next();
            let sent = sent && out.write_all(second).is_ok() && next();
            sent.then_some(()).ok_or(Failure::NotWritten)
        };
        let install = |path: &Path| {
            assert!(installing(shared) && fs::read(path).unwrap() == file);
            next();
            done.clone()
        };
        let way = Way {
            hold: &|| single::hold(&dir).map_err(|why| format!("{why:?}")),
            file: &dir.join(NAME),
            fetch: &fetch,
            may: &|_| Ok(()),
            install: &install,
        };
        let done = load(shared, news, &way);
        let _ = fs::remove_dir_all(&dir);
        done
    })));
}

/// What `update.txt` would say about this file.
pub(crate) fn news(file: &[u8]) -> News {
    let dir = test_dir(&format!("hash-{:?}", std::thread::current().id()));
    let path = dir.join("file");
    fs::write(&path, file).unwrap();
    let hash = sha256(&mut File::open(&path).unwrap()).unwrap();
    fs::remove_dir_all(dir).unwrap();
    News {
        version: "0.2.0".parse::<Version>().unwrap(),
        size: file.len() as u64,
        sha256: hash,
        min_schema: 1,
        new: Vec::new(),
    }
}

/// A download into a folder of its own, for `news`. The network gives `sent` in small pieces, and
/// `piece` runs before each.
struct Try {
    dir: PathBuf,
    shared: Arc<Shared>,
    news: News,
    may: Done,
    installed: Cell<u32>,
}

impl Try {
    fn new(test: &str, file: &[u8]) -> Try {
        let new = Try {
            dir: test_dir(&format!("update-{test}")),
            shared: Shared::new(None),
            news: news(file),
            may: Ok(()),
            installed: Cell::new(0),
        };
        claim(&new.shared, Now::Loading(progress(&new.news))).unwrap();
        new
    }

    fn file(&self) -> PathBuf {
        self.dir.join(NAME)
    }

    fn run(&self, fetch: Fetch, install: &dyn Fn(&Path) -> Done) -> Done {
        let way = Way {
            hold: &|| single::hold(&self.dir).map_err(|why| format!("{why:?}")),
            file: &self.file(),
            fetch,
            may: &|_| self.may.clone(),
            install: &|file| {
                self.installed.set(self.installed.get() + 1);
                install(file)
            },
        };
        load(&self.shared, &self.news, &way)
    }

    /// The same with these bytes from the network. Nothing may be installed, and no file stays.
    fn refused(&self, sent: &[u8]) -> String {
        let why = self.run(&sends(sent, &|_| ()), &|_| Ok(())).unwrap_err();
        assert_eq!(self.installed.get(), 0, "{why}");
        assert!(!self.file().exists(), "{why}");
        same(&why)
    }

    fn now(&self) -> Option<Progress> {
        match lock(&self.shared.update).now {
            Now::Loading(p) => Some(p),
            _ => None,
        }
    }
}

impl Drop for Try {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// What it says after that nothing was changed.
fn same(why: &str) -> String {
    let rest = why.strip_prefix("Nothing was changed. ");
    rest.expect(why).into()
}

/// As if the installer ran.
pub(crate) fn pretend_installing(shared: &Shared) {
    let last = Progress {
        done: 1,
        total: 1,
        last: true,
    };
    claim(shared, Now::Loading(last)).unwrap();
}

type Sends<'a> = dyn Fn(Wanted, u64, &mut dyn Write) -> Result<(), Failure> + 'a;

/// A network that does not care about the most it may send.
fn sends<'a>(bytes: &'a [u8], piece: &'a dyn Fn(usize)) -> Box<Sends<'a>> {
    Box::new(move |wanted, _, out| {
        assert_eq!(wanted, Wanted::Program("0.2.0".parse().unwrap()));
        for (i, part) in bytes.chunks(1000).enumerate() {
            piece(i);
            let done = out.flush().and_then(|()| out.write_all(part));
            done.map_err(|_| Failure::NotWritten)?;
        }
        Ok(())
    })
}

fn body() -> Vec<u8> {
    (0..50_000u32).map(|i| ((i * i) >> 5) as u8).collect()
}

#[test]
fn what_was_checked_cannot_be_changed_before_it_starts() {
    let body = body();
    let case = Try::new("held", &body);
    // An earlier download was cut off.
    fs::write(case.file(), "half").unwrap();
    let install = |file: &Path| {
        assert!(file == case.file() && fs::read(file).unwrap() == body);
        let last = Progress {
            done: 50_000,
            total: 50_000,
            last: true,
        };
        assert_eq!(case.now(), Some(last));
        assert!(installing(&case.shared));
        cancel(&case.shared);
        assert!(!lock(&case.shared.update).cancel, "too late");
        assert!(OpenOptions::new().write(true).open(file).is_err());
        assert!(OpenOptions::new().append(true).open(file).is_err());
        assert!(fs::remove_file(file).is_err());
        assert!(fs::rename(file, case.dir.join("other")).is_err());
        let other = case.dir.join("another");
        fs::write(&other, "another program").unwrap();
        assert!(fs::rename(&other, file).is_err());
        assert!(fs::rename(&case.dir, case.dir.with_extension("moved")).is_err());
        assert!(fs::read(file).unwrap() == body);
        Ok(())
    };
    // Nobody can read or change it while it is written either.
    let piece = |_| {
        assert!(File::open(case.file()).is_err());
        assert!(!installing(&case.shared));
    };
    assert_eq!(case.run(&sends(&body, &piece), &install), Ok(()));
    assert!(case.installed.get() == 1 && !case.file().exists());
    finish(&case.shared, Ok(()));
    assert!(!installing(&case.shared));
}

/// It is started while both handles are open.
#[test]
fn the_held_file_can_be_started() {
    let own = fs::read(std::env::current_exe().unwrap()).unwrap();
    let case = Try::new("start", &own);
    let fetch = |_, _, out: &mut dyn Write| out.write_all(&own).map_err(|_| Failure::NotWritten);
    let install = |file: &Path| {
        let out = Command::new(file).arg("--version").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let version = String::from_utf8(out.stdout).unwrap();
        assert_eq!(version.trim(), env!("CARGO_PKG_VERSION"));
        Ok(())
    };
    assert_eq!(case.run(&fetch, &install), Ok(()));
    assert_eq!(case.installed.get(), 1);
}

#[test]
fn only_the_signed_file_is_started() {
    let body = body();
    let case = Try::new("wrong", &body);
    let mut changed = body.clone();
    changed[31_234] ^= 1;
    assert_eq!(case.refused(&changed), WRONG);
    assert_eq!(case.refused(&body[..49_999]), WRONG);
    assert_eq!(case.refused(&[]), WRONG);
    assert_eq!(case.refused(&[&body[..], b"x"].concat()), WRONG);
    // Every way in which the network can fail, also after a part has come.
    use Failure::*;
    for failure in [
        NoConnection,
        NewPlace,
        BadAnswer,
        NotFound,
        TooLong,
        NotWritten,
        Off,
        Broken,
    ] {
        let fetch = |_, _, out: &mut dyn Write| {
            out.write_all(&body[..5000]).unwrap();
            Err(failure)
        };
        let why = case.run(&fetch, &|_| Ok(())).unwrap_err();
        assert_eq!(same(&why), reason(failure));
        assert!(!why.contains("No new version"), "that is about the news");
        assert!(case.installed.get() == 0 && !case.file().exists());
    }
}

#[test]
fn a_failed_installation_is_told_and_the_file_goes() {
    let body = body();
    let mut case = Try::new("failed", &body);
    let install = |_: &Path| Err("why".to_string());
    let done = case.run(&sends(&body, &|_| ()), &install);
    assert_eq!(done, Err("why".into()));
    assert!(!case.file().exists());
    finish(&case.shared, done);
    assert!(matches!(&lock(&case.shared.update).now, Now::Failed(why) if why == "why"));
    // Something else began during the download.
    case.may = Err("not now".into());
    case.installed.set(0);
    assert_eq!(case.refused(&body), "not now");
}

#[test]
fn a_folder_that_is_not_ours_gets_no_file() {
    let body = body();
    let case = Try::new("folder", &body);
    let way = Way {
        hold: &|| Err("not ours".into()),
        file: &case.file(),
        fetch: &|_, _, _| unreachable!(),
        may: &|_| Ok(()),
        install: &|_| unreachable!(),
    };
    let why = load(&case.shared, &case.news, &way).unwrap_err();
    assert_eq!(same(&why), "not ours");
    // What is in the way cannot be deleted: nothing is asked.
    fs::create_dir(case.file()).unwrap();
    let done = case.run(&|_, _, _| unreachable!(), &|_| Ok(()));
    assert!(done.is_err() && case.installed.get() == 0);
}

#[test]
fn a_download_can_be_cancelled_and_ends_with_the_program() {
    let body = body();
    for end in [false, true] {
        let case = Try::new(&format!("cancel-{end}"), &body);
        assert!(claim(&case.shared, Now::Idle).is_err(), "one at a time");
        let piece = |i| {
            assert!(i <= 20, "goes on");
            if i == 20 {
                assert_eq!(case.now().unwrap().done, 20_000);
                match end {
                    true => case.shared.end(),
                    false => cancel(&case.shared),
                }
            }
        };
        let done = case.run(&sends(&body, &piece), &|_| Ok(()));
        assert!(done.is_err() && case.installed.get() == 0 && !case.file().exists());
        finish(&case.shared, done);
        // The user knows that he has cancelled.
        let failed = matches!(lock(&case.shared.update).now, Now::Failed(_));
        assert_eq!(failed, end);
        claim(&case.shared, Now::Idle).unwrap();
    }
    // Between the last byte and the start.
    let case = Try::new("cancel-late", &body);
    let fetch = |_, _, out: &mut dyn Write| {
        out.write_all(&body).unwrap();
        cancel(&case.shared);
        Ok(())
    };
    assert!(case.run(&fetch, &|_| Ok(())).is_err());
    assert!(case.installed.get() == 0 && !case.file().exists());
}

#[test]
fn nothing_begins_in_the_middle_of_an_uninstallation() {
    let shared = Shared::new(None);
    let app = App {
        id: "id".into(),
        origin: Origin::Machine,
        name: "App".into(),
        publisher: String::new(),
        version: String::new(),
        size: None,
        date: None,
        last_used: None,
        icon: None,
        folder: None,
        named: false,
        how: How::Missing,
    };
    let why = "An app is being uninstalled.";
    for (step, stops) in [
        (Step::Preparing, true),
        (Step::Running { since: 1 }, true),
        (Step::Removing { done: 1, of: 2 }, true),
        (Step::Failed("why".into()), false),
    ] {
        *lock(&shared.uninstall) = Some(Flow {
            app: app.clone(),
            step,
        });
        // Other tests save dumps and move data meanwhile.
        let said = may_update(&shared).is_err_and(|e| e.starts_with(why));
        assert_eq!(said, stops);
    }
    // Without a click on a version that is offered, or in a copy that is not installed.
    assert!(start(&shared).is_err());
}
