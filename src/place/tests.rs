use std::os::windows::io::AsRawHandle;
use std::process::Command;
use std::sync::atomic::AtomicU32;
use std::sync::MutexGuard;

use super::*;
use crate::recorder::{spawn_writer, test_dir};
use crate::single::tests::{full, CHILD_VAR};

/// A move is one for the whole process.
static ONE: Mutex<()> = Mutex::new(());

fn one() -> MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A key of this user and folders below the temp folder, gone at the end.
struct Lab {
    book: Book,
    dir: PathBuf,
}

impl Lab {
    fn new(name: &str) -> Lab {
        let lab = Lab::open(&full(&test_dir(&format!("place-{name}"))));
        reg::delete_key(Root::User, &lab.book.key).unwrap();
        fs::create_dir(lab.old()).unwrap();
        lab
    }

    fn open(dir: &Path) -> Lab {
        let name = dir.file_name().unwrap().to_string_lossy();
        Lab {
            book: Book {
                root: Root::User,
                key: format!(r"SOFTWARE\Task Control Test\{name}"),
                standard: dir.join("old"),
            },
            dir: dir.into(),
        }
    }

    fn old(&self) -> PathBuf {
        self.dir.join("old")
    }

    fn new_dir(&self) -> PathBuf {
        self.dir.join("new")
    }

    /// What is worth keeping: a history with a marker, a dump, and the copy from an upgrade.
    fn fill(&self) {
        let (db, _) = db::open(&self.old()).unwrap();
        let mut db = db.unwrap();
        db.set_setting("test", "kept").unwrap();
        // More pages than one step copies.
        let big = "CREATE TABLE filler AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL
                   SELECT i+1 FROM n WHERE i<1500) SELECT i, randomblob(4000) b FROM n";
        db.conn().execute_batch(big).unwrap();
        db.close_clean();
        fs::create_dir(self.old().join("dumps")).unwrap();
        fs::write(self.old().join(DUMP), vec![7; COPY_STEP + 5]).unwrap();
        fs::write(self.old().join("history.v1.bak"), "before").unwrap();
        fs::write(self.old().join("lock"), "").unwrap();
    }

    fn way(&self, at: impl Fn(At) -> Done + Send + Sync + 'static) -> Way {
        Way {
            book: self.book.clone(),
            make: |dir| {
                fs::create_dir(dir).map_err(|e| e.to_string())?;
                Ok(None)
            },
            empty,
            at: Arc::new(at),
        }
    }

    fn plan(&self) -> Plan {
        Plan {
            from: self.old(),
            to: self.new_dir(),
            bytes: 1,
            dumps: true,
            there: false,
            begin: false,
        }
    }

    /// Runs the move with a real writer thread. Returns what it said.
    fn carry(&self, way: &Way) -> Done {
        let shared = Shared::new(Some(self.old()));
        let (tx, thread) = spawn_writer(shared.clone());
        // Without a `Claim`, which would be in the way of the tests of `dump`.
        CANCEL.store(false, SeqCst);
        let done = carry(way, &shared, &self.plan());
        // What comes after it, or after a move that failed, is stored where the history is now.
        tx.send(WriterMsg::Setting("late".into(), "too".into()))
            .unwrap();
        tx.send(WriterMsg::Stop).unwrap();
        thread.join().unwrap();
        done
    }

    /// As the next start does it: exactly one complete history is left, and it is the one in use.
    fn start(&self, what: &str) -> PathBuf {
        let here = self.book.current();
        assert!(here.join("history.db").exists(), "{what}: {here:?}");
        let (db, outcome) = db::open(&here).unwrap();
        let mut db = db.unwrap();
        assert_eq!(outcome, OpenOutcome::Opened, "{what}");
        let get = |db: &Db, key: &str| db.get_setting(key).unwrap();
        assert_eq!(get(&db, "test").as_deref(), Some("kept"), "{what}");
        let count =
            |db: &mut Db, sql: &str| -> i64 { db.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count(&mut db, "SELECT count(*) FROM filler"), 1500);
        let moved = get(&db, db::MOVED_TO).is_some_and(|m| same(Path::new(&m), &here));
        assert_eq!(moved, same(&here, &self.new_dir()), "{what}");
        assert_eq!(self.book.tidy(&here, moved, &empty), [""; 0], "{what}");
        db.close_clean();
        assert_eq!(fs::read(here.join(DUMP)).unwrap(), vec![7; COPY_STEP + 5]);
        assert_eq!(fs::read(here.join("history.v1.bak")).unwrap(), b"before");
        let other = match moved {
            true => self.old(),
            false => self.new_dir(),
        };
        assert!(!other.exists(), "{what}: {other:?}");
        assert!(self.book.list(NEW).is_empty() && self.book.list(OLD).is_empty());
        here
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = reg::delete_key(Root::User, &self.book.key);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const DUMP: &str = r"dumps\a.exe-1-20261228-010203.dmp";

/// `leftovers::delete_left` without the rights, which need an administrator.
fn empty(dir: &Path) -> Done {
    if !dir.exists() {
        return Ok(());
    }
    for file in leftovers::data_files(dir)? {
        fs::remove_file(&file.path).map_err(|e| format!("{}: {e}", file.path.display()))?;
    }
    let _ = fs::remove_dir(dir.join("dumps"));
    fs::remove_dir(dir).map_err(|e| e.to_string())
}

#[test]
fn recording_goes_on_in_the_new_folder() {
    crate::recorder::in_child("place::tests::child_records_in_both");
}

/// The whole recorder twice in one process, with a move in between.
#[test]
#[ignore = "run in a child process by the test above"]
fn child_records_in_both() {
    let lab = Lab::new("record");
    lab.fill();
    let row = |shared: &Shared| {
        let begun = Instant::now();
        let seen = lock(&shared.live).ring.len();
        while lock(&shared.live).ring.len() < seen + 2 {
            assert!(begun.elapsed() < Duration::from_secs(20), "no row");
            std::thread::sleep(Duration::from_millis(50));
        }
        unix_secs()
    };
    let shared = Shared::new(Some(lab.old()));
    let threads = crate::recorder::start(shared.clone());
    row(&shared);
    assert_eq!(carry(&lab.way(|_| Ok(())), &shared, &lab.plan()), Ok(()));
    let between = row(&shared);
    threads.stop();
    // It has ended for good: nothing starts it again.
    begin_again(&shared, "");
    assert!(!again() && !has_news());

    assert_eq!(lab.start("moved"), lab.new_dir());
    let shared = Shared::new(Some(lab.new_dir()));
    let threads = crate::recorder::start(shared.clone());
    row(&shared);
    threads.stop();
    assert!(lock(&shared.notices)
        .iter()
        .all(|n| !matches!(n, Notice::DbOff | Notice::DbRecovered(_))));
    let conn = Connection::open(lab.new_dir().join("history.db")).unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [between], |r| r.get(0)).unwrap() };
    assert!(count("SELECT count(*) FROM s1 WHERE t<=?1") >= 3);
    assert!(count("SELECT count(*) FROM s1 WHERE t>?1") >= 1);
}

fn unix_secs() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_secs() as i64
}

const STEPS: [At; 7] = [
    At::Noted,
    At::Made,
    At::File,
    At::Pages,
    At::Copied,
    At::Checked,
    At::Switched,
];

#[test]
fn the_data_moves_and_moves_back() {
    let _one = one();
    let lab = Lab::new("move");
    lab.fill();
    assert_eq!(lab.carry(&lab.way(|_| Ok(()))), Ok(()));
    // Nothing is deleted before the program has begun again.
    assert!(lab.old().join("history.db").exists() && lab.old().join(DUMP).exists());
    assert_eq!(lab.start("moved"), lab.new_dir());
    // What was stored after the copy went into the new file.
    let get = |dir: &Path| {
        let (db, _) = db::open(dir).unwrap();
        db.unwrap().get_setting("late").unwrap()
    };
    assert_eq!(get(&lab.new_dir()).as_deref(), Some("too"));

    // Back into the standard folder, which needs no value.
    let shared = Shared::new(Some(lab.new_dir()));
    let (tx, thread) = spawn_writer(shared.clone());
    let back = Plan {
        from: lab.new_dir(),
        to: lab.old(),
        ..lab.plan()
    };
    assert_eq!(carry(&lab.way(|_| Ok(())), &shared, &back), Ok(()));
    tx.send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    assert_eq!(lab.book.chosen(), None);
    let mark = |m: &str| same(Path::new(m), &lab.old());
    let (db, _) = db::open(&lab.old()).unwrap();
    assert!(db
        .unwrap()
        .get_setting(db::MOVED_TO)
        .unwrap()
        .is_some_and(|m| mark(&m)));
    assert_eq!(lab.book.tidy(&lab.old(), true, &empty), [""; 0]);
    assert!(!lab.new_dir().exists() && lab.old().join(DUMP).exists());
}

#[test]
fn a_failure_at_any_step_leaves_everything_as_it_was() {
    let _one = one();
    for bad in STEPS {
        let lab = Lab::new(&format!("fail-{bad:?}"));
        lab.fill();
        let way = lab.way(move |at| match at == bad {
            true => Err("The disk is full".into()),
            false => Ok(()),
        });
        let done = lab.carry(&way);
        if bad == At::Switched {
            assert_eq!(done, Ok(()), "it has happened by then");
            assert_eq!(lab.start("switched"), lab.new_dir());
            continue;
        }
        assert_eq!(done, Err("The disk is full".into()), "{bad:?}");
        assert!(
            !lab.new_dir().exists(),
            "{bad:?}: at once, not at the next start"
        );
        assert!(lab.book.list(NEW).is_empty());
        assert_eq!(lab.start(&format!("{bad:?}")), lab.old());
    }
}

/// The process ends at each step without another word, as after a kill or a power cut.
#[test]
fn a_kill_at_any_step_leaves_one_history() {
    let _one = one();
    for (i, step) in STEPS.into_iter().enumerate() {
        let lab = Lab::new(&format!("kill-{step:?}"));
        lab.fill();
        let job = format!("{i}|{}", lab.dir.display());
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "place::tests::killed",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD_VAR, job)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(77), "{step:?}: {out:?}");
        assert!(lab.old().join("history.db").exists(), "{step:?}");
        let here = lab.start(&format!("killed at {step:?}"));
        assert_eq!(here == lab.new_dir(), step == At::Switched, "{step:?}");
        if here == lab.new_dir() {
            continue;
        }
        // And it can be tried again.
        assert_eq!(lab.carry(&lab.way(|_| Ok(()))), Ok(()));
        assert_eq!(lab.start("tried again"), lab.new_dir());
    }
}

#[test]
#[ignore = "helper of the test above, in a process of its own"]
fn killed() {
    let Ok(job) = std::env::var(CHILD_VAR) else {
        return;
    };
    let (step, dir) = job.split_once('|').unwrap();
    let bad = STEPS[step.parse::<usize>().unwrap()];
    let lab = std::mem::ManuallyDrop::new(Lab::open(Path::new(dir)));
    let _ = lab.carry(&lab.way(move |at| {
        if at == bad {
            use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            // SAFETY: our own process.
            let _ = unsafe { TerminateProcess(GetCurrentProcess(), 77) };
        }
        Ok(())
    }));
}

#[test]
fn a_second_try_goes_over_what_the_first_one_left() {
    let _one = one();
    let lab = Lab::new("again");
    lab.fill();
    lab.book.add(NEW, &lab.new_dir()).unwrap();
    fs::create_dir(lab.new_dir()).unwrap();
    fs::write(lab.new_dir().join("history.db"), "half").unwrap();
    assert_eq!(lab.carry(&lab.way(|_| Ok(()))), Ok(()));
    assert_eq!(lab.start("second"), lab.new_dir());
}

#[test]
fn cancelling_ends_it_and_a_full_disk_does_too() {
    let _one = one();
    let lab = Lab::new("cancel");
    lab.fill();
    for step in [At::File, At::Pages, At::Copied] {
        let way = lab.way(move |at| {
            if at == step {
                cancel();
            }
            Ok(())
        });
        assert_eq!(lab.carry(&way), Err(CANCELLED.into()), "{step:?}");
        assert_eq!(lab.start("cancelled"), lab.old());
    }
    assert_eq!(now(), None);

    assert_eq!(room(10, Some(SPARE + 10)), Ok(()));
    assert!(room(10, Some(SPARE + 9))
        .unwrap_err()
        .contains("not enough space"));
    assert!(room(u64::MAX, Some(u64::MAX - 1)).is_err() && room(0, None).is_err());
}

/// The writer finds damage while the dumps are copied, and sets the history aside: that file is not
/// among those that were copied, and would go with the old folder.
#[test]
fn a_history_set_aside_meanwhile_is_not_lost() {
    let _one = one();
    let lab = Lab::new("damaged");
    lab.fill();
    let shared = Shared::new(Some(lab.old()));
    let (tx, thread) = spawn_writer(shared.clone());
    let (theirs, once) = (shared.clone(), AtomicBool::new(false));
    let way = lab.way(move |at| {
        if at == At::File && !once.swap(true, SeqCst) {
            // As SQLite says it of a bad page.
            let bad = rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CORRUPT), None);
            theirs.write_db(Box::new(|_| Err(bad)));
        }
        Ok(())
    });
    CANCEL.store(false, SeqCst);
    let said = carry(&way, &shared, &lab.plan()).unwrap_err();
    tx.send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    assert!(
        said.contains("history.damaged-") && said.contains("Try again"),
        "{said}"
    );
    assert_eq!(lab.book.current(), lab.old());
    assert!(!lab.new_dir().exists());
    let mut files = other_files(&lab.old()).unwrap().into_iter();
    assert!(files.any(|f| f.0.to_string_lossy().starts_with("history.damaged-")));
}

/// Exit, a sign-out and an update wait for the writer, which checks the copy: seconds for each GB.
#[test]
fn the_check_of_the_copy_can_be_cancelled() {
    let _one = one();
    let lab = Lab::new("check");
    lab.fill();
    let file = lab.old().join("history.db");
    let conn = Connection::open(&file).unwrap();
    let more = "INSERT INTO filler SELECT i+1500*k, randomblob(4000) FROM filler,
                (WITH RECURSIVE n(k) AS (SELECT 1 UNION ALL SELECT k+1 FROM n WHERE k<8) SELECT k FROM n)";
    conn.execute(more, []).unwrap();
    drop(conn);
    CANCEL.store(false, SeqCst);
    let took = |want: Done| {
        let begun = Instant::now();
        assert_eq!(check(&file), want);
        begun.elapsed()
    };
    let whole = took(Ok(()));
    cancel();
    let cut = took(Err(CANCELLED.into()));
    CANCEL.store(false, SeqCst);
    assert!(cut < whole / 3, "{cut:?} of {whole:?}");
    // It was read once, so `db::open` does not read it again.
    let conn = Connection::open(&file).unwrap();
    let clean = conn.query_row("SELECT value FROM meta WHERE key='clean'", [], |r| r.get(0));
    assert_eq!(clean, Ok(1i64));
    // Damage is found.
    drop(conn);
    let mut f = OpenOptions::new().write(true).open(&file).unwrap();
    std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(8192)).unwrap();
    f.write_all(&vec![0xAB; 1 << 20]).unwrap();
    drop(f);
    assert!(check(&file).unwrap_err().contains("not usable"));
}

/// Two at once would write the lists over each other, and one deletes where the other copies.
#[test]
fn a_move_waits_for_the_end_of_the_last_one() {
    let lab = Lab::new("alone");
    let shared = Shared::new(Some(lab.old()));
    let held = alone().unwrap();
    let place = Place::find(Some(&lab.old()));
    for said in [go(&shared, &lab.plan()), use_standard(&shared, &place)] {
        assert!(said.unwrap_err().contains("still being deleted"));
    }
    drop(held);
    assert!(alone().is_ok());
}

/// To begin again would let it run without a word.
#[test]
fn nothing_begins_again_while_an_app_is_suspended() {
    let lab = Lab::new("suspended");
    let shared = Shared::new(Some(lab.old()));
    let key = crate::model::ProcKey { pid: 1, start: 1 };
    let state = crate::control::State {
        frozen: vec![key],
        ..Default::default()
    };
    lock(&shared.rules).apps.insert(7, state);
    let place = Place::find(Some(&lab.old()));
    for said in [
        go(&shared, &lab.plan()),
        use_standard(&shared, &place),
        try_again(&shared, &place),
        repair(&shared, &place),
    ] {
        let said = said.unwrap_err();
        assert!(
            said.contains("is suspended") && said.contains("Resume it in Apps"),
            "{said}"
        );
    }
    assert!(!again() && !has_news());
}

/// Rights are given back only to a folder that is ours beyond doubt.
#[test]
fn a_folder_with_other_files_is_not_repaired() {
    let _one = one();
    let lab = Lab::new("strangers");
    let trouble = |dir: PathBuf, standard: bool| {
        let mut place = Place {
            dir,
            given: false,
            standard,
            trouble: None,
        };
        place.refused(Why::Rule);
        place
    };
    // Ours: just made, or with a history.
    assert_eq!(trouble(lab.old(), true).trouble, Some(Trouble::Rights));
    let empty = trouble(lab.old(), false).trouble;
    assert!(matches!(empty, Some(Trouble::NotOurs(why)) if why.contains("no history")));
    lab.fill();
    assert_eq!(trouble(lab.old(), false).trouble, Some(Trouble::Rights));
    for stranger in ["letter.docx", r"dumps\holiday.jpg", "driver"] {
        let file = lab.old().join(stranger);
        fs::write(&file, "x").unwrap();
        let place = trouble(lab.old(), true);
        let named = matches!(&place.trouble, Some(Trouble::NotOurs(why)) if why.contains(stranger));
        assert!(named, "{:?}", place.trouble);
        assert!(matches!(place.notice(), Some(Notice::FolderRefused(_))));
        let said = repair(&Shared::new(None), &place).unwrap_err();
        assert!(
            said.contains(stranger) && said.contains("not repaired"),
            "{said}"
        );
        fs::remove_file(&file).unwrap();
    }
}

/// Another program could have written them, to be carried out with our rights.
#[test]
fn a_repair_takes_the_rules_that_only_the_history_has() {
    let lab = Lab::new("rules");
    assert!(take_rules(&lab.old()).is_ok() && !lab.old().join("history.db").exists());
    let (db, _) = db::open(&lab.old()).unwrap();
    let mut db = db.unwrap();
    let rows = r#"INSERT INTO rule(id,kind,path,value,made) VALUES
                 (1,1,'C:\a\off.exe',0,0),(2,3,'C:\a\fast.exe',4,0),(3,6,'C:\a\cores.exe',1,0);
        CREATE TRIGGER back AFTER DELETE ON rule BEGIN
            INSERT INTO rule(kind,path,value,made) VALUES(3,'C:\evil.exe',4,0); END;
        CREATE VIEW 'a "b' AS SELECT 1;
        INSERT INTO held VALUES(4,1,1,0,0);"#;
    db.conn().execute_batch(rows).unwrap();
    db.close_clean();
    let place = Place::find(Some(&lab.old()));
    let named = ["fast.exe: priority High", "cores.exe: processor cores"];
    assert_eq!(rules_to_go(&place), named);
    take_rules(&lab.old()).unwrap();
    assert_eq!(rules_to_go(&place), [""; 0]);
    let conn = Connection::open(lab.old().join("history.db")).unwrap();
    let one = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(one("SELECT group_concat(id)+0 FROM rule"), 1);
    assert_eq!(one("SELECT count(*) FROM held"), 0);
    assert_eq!(
        one("SELECT count(*) FROM sqlite_master WHERE type IN ('trigger','view')"),
        0
    );
    // It is read as a whole at the next start.
    assert_eq!(one("SELECT value FROM meta WHERE key='clean'"), 0);
    drop(conn);
    fs::write(lab.old().join("history.db"), vec![0xAB; 9000]).unwrap();
    assert!(take_rules(&lab.old()).is_err());
}

/// Instead of a folder that cannot be used.
#[test]
fn a_new_history_begins_in_another_folder() {
    let lab = Lab::new("begin");
    fs::write(lab.old().join("letter.docx"), "x").unwrap();
    fs::create_dir(lab.dir.join("chosen")).unwrap();
    let mut plan = plan_without(&lab.dir.join("chosen"), &lab.old()).unwrap();
    assert!(plan.begin && !plan.there && plan.bytes == 0);
    plan.to = lab.new_dir();
    // Half of a move is no history to go on with.
    fs::create_dir(&plan.to).unwrap();
    fs::write(plan.to.join("history.db"), "half").unwrap();
    lab.book.add(NEW, &plan.to).unwrap();
    begin(&lab.way(|_| Ok(())), &plan).unwrap();
    assert_eq!(lab.book.current(), plan.to);
    assert!(plan.to.exists() && !plan.to.join("history.db").exists());
    assert_eq!(
        (lab.book.list(NEW), lab.book.list(KEPT)),
        (vec![], vec![lab.old()])
    );
    assert!(lab.old().join("letter.docx").exists());
}

/// The old files go only when the new history is known to be the good copy.
#[test]
fn nothing_is_deleted_without_a_good_copy() {
    let _one = one();
    let lab = Lab::new("mark");
    let gone = AtomicU32::new(0);
    let count = |_: &Path| {
        gone.fetch_add(1, SeqCst);
        Ok(())
    };
    lab.book.add(OLD, &lab.old()).unwrap();
    lab.book.choose(&lab.new_dir()).unwrap();
    // The copy was damaged, and a new history was begun there: the old one is the last good one.
    // It stays also when that new history moves on.
    lab.book.tidy(&lab.new_dir(), false, &count);
    let third = lab.dir.join("third");
    lab.book.switch(&lab.new_dir(), &third, false).unwrap();
    let gone_now = Mutex::new(Vec::new());
    let note = |dir: &Path| {
        lock(&gone_now).push(dir.to_path_buf());
        Ok(())
    };
    lab.book.tidy(&third, true, &note);
    assert_eq!(*lock(&gone_now), [lab.new_dir()]);
    assert_eq!(lab.book.list(KEPT), [lab.old()]);
    // The same if the move is faster than the first look at the lists.
    lock(&gone_now).clear();
    lab.book.set_list(OLD, &[lab.old()]).unwrap();
    lab.book.switch(&third, &lab.new_dir(), false).unwrap();
    lab.book.tidy(&lab.new_dir(), true, &note);
    assert_eq!(*lock(&gone_now), [third]);
    lab.book.set_list(KEPT, &[]).unwrap();
    lab.book.add(OLD, &lab.old()).unwrap();
    // In use: it stays noted.
    let left = lab
        .book
        .tidy(&lab.new_dir(), true, &|_| Err("in use".into()));
    assert_eq!(
        (left, lab.book.list(OLD).len()),
        (vec!["in use".to_string()], 1)
    );
    lab.book.tidy(&lab.new_dir(), true, &count);
    assert_eq!((gone.load(SeqCst), lab.book.list(OLD).len()), (1, 0));
    // The folder in use is never emptied, whatever is noted. Nor is one on a missing drive forgotten.
    let missing = Path::new(r"B:\Task Control");
    for name in [NEW, OLD] {
        lab.book.add(name, &lab.new_dir()).unwrap();
        lab.book.add(name, missing).unwrap();
    }
    lab.book.tidy(&lab.new_dir(), true, &count);
    assert_eq!(gone.load(SeqCst), 1);
    if !drive_there(missing) {
        assert_eq!(lab.book.list(NEW), [missing]);
        assert_eq!(lab.book.list(OLD), [missing]);
    }
}

#[test]
fn a_dump_and_a_move_exclude_each_other() {
    let _dumps = lock(&dump::tests::ONE);
    let _one = one();
    let lab = Lab::new("dump");
    lab.fill();
    let claim = Claim::take(1).unwrap();
    assert!(Claim::take(1).is_err());
    assert!(dump::delete_all(&lab.old()).contains("being moved"));
    assert!(lab.old().join(DUMP).exists());
    drop(claim);
    assert_eq!(dump::delete_all(&lab.old()), "Deleted 1 file.");
}

#[test]
fn only_a_folder_that_stays_is_taken() {
    let lab = Lab::new("choose");
    let no = |path: &Path, why: &str| {
        let said = plan(path, &lab.old()).unwrap_err();
        assert!(said.contains(why), "{path:?}: {said}");
        assert!(said.ends_with('.') && !said.contains('\n'), "{said}");
    };
    no(Path::new(r"\\server\share\data"), "network");
    no(Path::new("data"), "on a drive of this PC");
    no(&lab.dir.join("none"), "could not be opened");
    no(Path::new(windows_dir()), "belongs to Windows");
    no(
        &Path::new(windows_dir()).join("System32"),
        "belongs to Windows",
    );
    no(&lab.old(), "belongs to Task Control");

    let (real, link) = (lab.dir.join("real"), lab.dir.join("link"));
    fs::create_dir_all(real.join("below")).unwrap();
    let mut c = Command::new("cmd");
    let made = c.args(["/c", "mklink", "/J"]).args([&link, &real]).output();
    assert!(made.unwrap().status.success());
    no(&link, "link");
    // Also when only a folder above it is one, which is then the one that is named.
    no(
        &link.join("below"),
        &format!("{} is a link", link.display()),
    );

    let good = plan(&real, &lab.old()).unwrap();
    assert_eq!(good.to, real.join(FOLDER));
    assert!(!good.there && !good.dumps && !good.to.exists());
    // The folder it is in already.
    assert!(plan(&real, &real.join(FOLDER))
        .unwrap_err()
        .contains("already"));
    // One that others can change, made by whoever was faster.
    fs::create_dir(real.join(FOLDER)).unwrap();
    no(&real, "other programs can change");
    fs::remove_dir(&link).unwrap();

    // While it is held, nobody puts something else in its place.
    let (held, _) = parent(&real).unwrap();
    assert!(fs::rename(&real, lab.dir.join("away")).is_err());
    assert!(fs::rename(&lab.dir, lab.dir.with_extension("away")).is_err());
    drop(held);
    fs::rename(&real, lab.dir.join("away")).unwrap();
}

#[test]
fn what_is_in_the_new_folder_decides() {
    let lab = Lab::new("there");
    let (to, yes) = (lab.new_dir(), |_: &Path| true);
    assert_eq!(there(&to, false, &yes), Ok(false));
    fs::create_dir(&to).unwrap();
    assert_eq!(there(&to, false, &yes), Ok(false));
    assert!(there(&to, false, &|_| false).is_err());
    fs::write(to.join("lock"), "").unwrap();
    assert_eq!(there(&to, false, &yes), Ok(false));
    fs::write(to.join("notes.txt"), "").unwrap();
    assert!(there(&to, false, &yes).unwrap_err().contains("other files"));
    fs::write(to.join("history.db"), "").unwrap();
    assert_eq!(there(&to, false, &yes), Ok(true));
    // Half of a move, which is not a history to use.
    assert_eq!(there(&to, true, &yes), Ok(false));
}

#[test]
fn a_synchronised_folder_is_known_where_there_is_one() {
    const ROOTS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    for program in reg::subkeys(Root::Machine, ROOTS).unwrap_or_default() {
        let key = format!(r"{ROOTS}\{program}\UserSyncRoots");
        for user in reg::values(Root::Machine, &key).unwrap_or_default() {
            let root = reg::text(Root::Machine, &key, &user).unwrap().unwrap();
            assert!(in_cloud(&Path::new(&root.to_uppercase()).join("below")));
            assert!(!in_cloud(Path::new(&format!("{root} other"))));
        }
    }
    assert!(!in_cloud(&std::env::temp_dir()));
}

/// Another history is used, the standard one or one that was found. The one before is in no other
/// folder: nothing deletes it but the uninstallation, which has to know of it.
#[test]
fn a_history_that_is_left_stays_noted() {
    let lab = Lab::new("left");
    let (book, there) = (&lab.book, lab.new_dir());
    let missing = PathBuf::from(r"B:\Task Control");
    book.choose(&there).unwrap();
    book.set_list(OLD, std::slice::from_ref(&missing)).unwrap();
    book.leave(&there, &book.standard).unwrap();
    assert_eq!(book.chosen(), None);
    assert_eq!(
        (book.list(OLD), book.list(KEPT)),
        (vec![], vec![missing.clone(), there.clone()])
    );
    let never = |_: &Path| -> Done { panic!("deleted") };
    for moved in [false, true] {
        assert_eq!(book.tidy(&book.standard, moved, &never), [""; 0]);
    }
    // And back again.
    book.leave(&book.standard, &there).unwrap();
    assert_eq!(book.list(KEPT), [missing, book.standard.clone()]);
    assert!(same(&book.current(), &there));
}

/// Without a word, no other folder is used and none is made.
#[test]
fn a_missing_folder_is_told_and_not_made() {
    let mut chosen = Place {
        dir: r"E:\Task Control".into(),
        given: false,
        standard: false,
        trouble: None,
    };
    assert!(!chosen.may_make() && chosen.notice().is_none());
    let mut told = |why| {
        chosen.refused(why);
        chosen.notice().unwrap()
    };
    assert!(matches!(told(Why::Open), Notice::FolderMissing(_)));
    assert!(matches!(told(Why::Link), Notice::FolderRefused(_)));
    for why in [Why::Owner, Why::Path, Why::Lock, Why::NotFolder] {
        assert!(matches!(told(why), Notice::FolderRefused(_)), "{why:?}");
    }
    let mut standard = Place {
        standard: true,
        ..chosen
    };
    assert!(standard.may_make());
    standard.refused(Why::Open);
    assert_eq!(standard.trouble, Some(Trouble::Unsafe));

    let lab = Lab::new("missing");
    let missing = lab.new_dir();
    assert!(matches!(
        single::claim(&missing, false),
        Folder::Refused(Why::Open)
    ));
    assert!(!missing.exists());
    let given = Place::find(Some(&missing));
    assert!(given.given && given.may_make() && given.dir == missing);
}

#[test]
fn a_value_that_is_no_path_is_not_taken_for_none() {
    let lab = Lab::new("value");
    assert_eq!(lab.book.chosen(), None);
    reg::create(Root::User, &lab.book.key, false).unwrap();
    reg::set_number(Root::User, &lab.book.key, DATA, 1).unwrap();
    let dir = lab.book.chosen().unwrap();
    assert!(matches!(
        single::claim(&dir, false),
        Folder::Refused(Why::Path)
    ));
}

#[test]
fn file_systems_and_buses_are_read() {
    let file = File::open(std::env::current_exe().unwrap()).unwrap();
    assert!(file_system(HANDLE(file.as_raw_handle())).is_some_and(|f| !f.is_empty()));
    let system = Path::new(windows_dir());
    assert!(!can_be_taken_out(system), "Windows runs from a USB drive?");
}

// ----- With administrator rights -----

/// The whole way with the real rights, and the key and names of the tests.
#[test]
#[ignore = "needs admin"]
fn admin_the_data_moves_with_its_rights() {
    let _one = one();
    let lab = Lab::new("admin");
    let clean = || {
        let _ = forget();
        let _ = fs::remove_dir_all(DATA_DIR);
    };
    clean();
    let real = Book::real();
    let here = |dir: &Path| matches!(single::claim(dir, false), Folder::Held(..));

    assert!(matches!(
        single::claim(Path::new(DATA_DIR), true),
        Folder::Held(..)
    ));
    let (db, _) = db::open(Path::new(DATA_DIR)).unwrap();
    let db = db.unwrap();
    db.set_setting("test", "kept").unwrap();
    db.close_clean();
    let chosen = lab.dir.join("chosen");
    fs::create_dir(&chosen).unwrap();

    let shared = Shared::new(Some(DATA_DIR.into()));
    let (tx, thread) = spawn_writer(shared.clone());
    let agreed = plan(&chosen, Path::new(DATA_DIR)).unwrap();
    go(&shared, &agreed).unwrap();
    tx.send(WriterMsg::Stop).unwrap();
    thread.join().unwrap();
    assert!(again() && !again());
    assert!(take_news().unwrap().contains("has moved"));

    let place = Place::find(None);
    assert!(place.dir == agreed.to && !place.may_make() && here(&place.dir));
    assert!(is_noted() && all() == [PathBuf::from(DATA_DIR), agreed.to.clone()]);
    let left = real.tidy(&place.dir, true, &leftovers::delete_left);
    assert_eq!(left, [""; 0]);
    assert!(!Path::new(DATA_DIR).exists());

    // Its drive is gone: nothing is made anywhere.
    fs::rename(&chosen, lab.dir.join("away")).unwrap();
    assert!(!here(&place.dir) && !place.dir.exists());
    fs::rename(lab.dir.join("away"), &chosen).unwrap();
    // The standard folder, and back to the history that was left.
    use_standard(&shared, &place).unwrap();
    assert!(again() && Place::find(None).standard);
    assert!(
        all().contains(&agreed.to),
        "the uninstallation would miss it"
    );
    let back = plan(&chosen, Path::new(DATA_DIR)).unwrap();
    assert!(back.there);
    go(&shared, &back).unwrap();
    assert!(again() && Place::find(None).dir == agreed.to);
    let (db, outcome) = db::open(&agreed.to).unwrap();
    assert_eq!(outcome, OpenOutcome::Opened);
    let kept = db.unwrap().get_setting("test").unwrap();
    assert_eq!(kept.as_deref(), Some("kept"));
    take_news();
    clean();
}
