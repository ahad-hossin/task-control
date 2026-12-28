//! The whole way from the translator to a flag, and that nothing else can happen on it.

mod names;

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, sync_channel, Receiver};
use std::thread::{sleep, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::Connection;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, CREATE_NO_WINDOW};

use super::pipe::tests::{new_name, test_rights};
use super::pipe::{talk, Caller};
use super::serve::{reply, Limits, PER_MINUTE};
use super::view::{View, ON};
use super::wire::{decode_answer, encode, Ask, Status, MAX_REQUEST};
use super::*;
use crate::control::Job;
use crate::model::Entry;
use crate::pack;
use crate::recorder::{spawn_writer, test_dir, Notice, Reply, WriterMsg};
use crate::sample::SamplerCmd;
use crate::single::tests::{run_child_unelevated, CHILD_VAR};
use crate::single::Who;
use crate::ui::gfx::testutil::{mb, memory};

const MS: fn(u64) -> Duration = Duration::from_millis;

/// A history of its own, and the other ends of the channels with which one can act.
struct Rig {
    shared: Arc<Shared>,
    control: Receiver<Job>,
    sampler: Receiver<SamplerCmd>,
    writer: Option<JoinHandle<()>>,
    dir: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let dir = test_dir(&format!("ai-{name}"));
        let shared = Shared::new(Some(dir.clone()));
        let writer = Some(spawn_writer(shared.clone()).1);
        let ((to_control, control), (to_sampler, sampler)) = (channel(), channel());
        shared.control.set(to_control).unwrap();
        shared.sampler.set(to_sampler).unwrap();
        let rig = Rig {
            shared,
            control,
            sampler,
            writer,
            dir,
        };
        rig.db(|_| Ok(())); // the settings are read by now
        rig.set(ON, "1");
        rig
    }

    fn set(&self, key: &str, value: &str) {
        let msg = WriterMsg::Setting(key.into(), value.into());
        self.shared.writer.get().unwrap().send(msg).unwrap();
        self.db(|_| Ok(()));
    }

    fn db<T: Send + 'static>(
        &self,
        job: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> T {
        let (tx, rx) = sync_channel(1);
        self.shared.write_db(Box::new(move |db| {
            let _ = tx.send(job(db.conn())?);
            Ok(Reply::Done)
        }));
        rx.recv_timeout(Duration::from_secs(60)).unwrap()
    }

    /// An added client, which the user has allowed if `caller` has come with its key.
    fn client(&self, caller: Option<Caller>) -> ([u8; 16], i64) {
        let key = decide::add_client(&self.shared, "Claude Desktop").unwrap();
        let id = self.db(clients::list).last().unwrap().id;
        if let Some(caller) = caller {
            self.db(move |db| clients::came(db, id, &caller, 1));
            decide::allow(&self.shared, id);
        }
        (key, id)
    }

    fn until(&self, access: Access) {
        let began = Instant::now();
        while *lock(&self.shared.ai_access) != access {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "never {access:?}"
            );
            sleep(MS(5));
        }
    }

    fn app(&self) -> u32 {
        let own = std::env::current_exe().unwrap();
        let mut apps = lock(&self.shared.apps);
        let id = apps.intern(own.to_str().unwrap());
        apps.set_info(id, "Strange", "Nobody");
        id
    }

    fn log(&self) -> Vec<(u8, Status)> {
        let all = self.db(|db| clients::recent(db, 10_000));
        all.into_iter().rev().map(|e| (e.ask, e.status)).collect()
    }

    /// All that is stored but the tables of the AI.
    fn everything(&self) -> Vec<(String, Vec<Vec<Value>>)> {
        self.db(|db| {
            let mut tables = db.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
            let tables = tables.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for table in tables {
                let table = table?;
                if ["ai_client", "ai_log", "flag", "sqlite_sequence"].contains(&&*table) {
                    continue;
                }
                let mut rows = db.prepare(&format!("SELECT * FROM {table}"))?;
                let n = rows.column_count();
                let rows = rows.query_map([], |r| (0..n).map(|i| r.get(i)).collect())?;
                out.push((table, rows.collect::<rusqlite::Result<_>>()?));
            }
            Ok(out)
        })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.shared.writer.get().unwrap().send(WriterMsg::Stop);
        let _ = self.writer.take().unwrap().join();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn somebody() -> Caller {
    Caller {
        path: r"C:\Program Files\Claude\claude.exe".into(),
        signer: Some("Anthropic, PBC".into()),
        sha256: Some([7; 32]),
    }
}

fn ask_for(view: &View, limits: &mut Limits, key: &[u8; 16], ask: &Ask) -> (Status, String) {
    let bytes = encode(key, ask).unwrap();
    let (status, json, _) = reply(view, limits, &bytes, Instant::now(), || Some(somebody()));
    (status, json)
}

fn flag(about: About) -> Ask {
    Ask::Flag(NewFlag {
        about,
        level: Level::Dangerous,
        reason: "It looks strange.".into(),
        evidence: vec!["no signature".into()],
        suggest: Suggest::End,
    })
}

fn every_ask(app: u32) -> Vec<Ask> {
    let mut all = vec![
        Ask::Overview,
        Ask::Apps {
            search: "a'; DROP TABLE app; --".into(),
            running: false,
            unsigned: false,
            new_days: 0,
            after: 0,
            limit: 100,
        },
        Ask::App { id: app, days: 30 },
        Ask::Startup { after: 0 },
        Ask::Events {
            group: None,
            app: None,
            from: 0,
            to: 0,
            after: 0,
        },
        Ask::Connections {
            app: None,
            after: 0,
        },
        Ask::Flags {
            state: None,
            after: 0,
        },
        flag(About::App(app)),
        flag(About::Startup("0123456789ab".into())),
        flag(About::Service("0123456789ab".into())),
        flag(About::Driver("0123456789ab".into())),
        flag(About::Event(1)),
    ];
    all.extend([true, false].map(|drivers| Ask::Services {
        drivers,
        running: false,
        search: String::new(),
        after: 0,
    }));
    all
}

/// The user's language changes nothing for an AI.
#[test]
fn every_answer_is_in_english() {
    use crate::lang::{within, Lang};
    let rig = Rig::new("english");
    let app = rig.app();
    let (key, _) = rig.client(Some(somebody()));
    rig.db(|db| {
        db.execute_batch(
            "INSERT INTO event(t,until,kind,key,subject,detail,n,read)
             VALUES(strftime('%s')-60,strftime('%s')-60,3,'a','Chatter','File: C:\\a.exe',1,0)",
        )
    });
    let view = View::new(rig.shared.clone());
    let asks = every_ask(app);
    let events = asks.iter().find(|a| matches!(a, Ask::Events { .. }));
    let answer = |ask| ask_for(&view, &mut Limits::default(), &key, ask).1;
    let english = answer(events.unwrap());
    assert!(
        english.contains(crate::events::Kind::Camera.title()),
        "{english}"
    );
    assert_eq!(within(Lang::German, || answer(events.unwrap())), english);
}

/// The user's rule: "it must not do any action by himself."
#[test]
fn no_question_does_anything() {
    let rig = Rig::new("nothing");
    let app = rig.app();
    let (key, id) = rig.client(Some(somebody()));
    rig.db(|db| {
        db.execute_batch("INSERT INTO rule(kind,path,made) VALUES(1,'C:\\x.exe',1)")?;
        Ok(())
    });
    let view = View::new(rig.shared.clone());
    let settings = lock(&rig.shared.settings).clone();
    let before = rig.everything();
    assert!(before
        .iter()
        .any(|(t, rows)| t == "rule" && rows.len() == 1));

    let mut requests = Vec::new();
    for ask in every_ask(app) {
        let (status, json) = ask_for(&view, &mut Limits::default(), &key, &ask);
        // There is nothing with the made-up IDs.
        let made_up = matches!(&ask, Ask::Flag(f) if f.about != About::App(app));
        let want = if made_up { Status::Bad } else { Status::Ok };
        assert_eq!(status, want, "{ask:?}: {json}");
        requests.push(encode(&key, &ask).unwrap());
    }
    // And whatever else one can send with a good key.
    let mut seed = 1u64;
    let mut random = move |below: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 33) as usize % below
    };
    for i in 0..400 {
        let mut bytes = requests[i % requests.len()].clone();
        for _ in 0..=random(3) {
            let at = 17 + random(bytes.len() - 17);
            bytes[at] = random(256) as u8;
        }
        if i % 7 == 0 {
            bytes.truncate(random(bytes.len()));
        }
        let limits = &mut Limits::default();
        reply(&view, limits, &bytes, Instant::now(), || Some(somebody()));
    }

    assert!(rig.control.try_recv().is_err());
    assert!(rig.sampler.try_recv().is_err());
    assert_eq!(rig.everything(), before);
    assert_eq!(*lock(&rig.shared.settings), settings);
    let all = rig.db(clients::list);
    assert_eq!((all.len(), all[0].id), (1, id));
    assert_eq!(all[0].state, ClientState::Allowed);
    let flags = rig.db(flags::list);
    assert!(flags
        .iter()
        .all(|f| f.state == FlagState::Waiting && f.client == id));
}

/// The program that asks is read only for somebody who may ask, and nobody is told more than
/// they should be.
#[test]
fn each_step_comes_before_the_next() {
    let rig = Rig::new("order");
    let view = View::new(rig.shared.clone());
    let (key, id) = rig.client(None);
    let limits = &mut Limits::default();
    let now = Instant::now();
    let good = encode(&key, &Ask::Overview).unwrap();
    let mut asked = 0;
    let mut say = |bytes: &[u8], limits: &mut Limits, now: Instant| {
        let (status, json, entry) = reply(&view, limits, bytes, now, || {
            asked += 1;
            Some(somebody())
        });
        (
            status,
            json.is_empty(),
            entry.is_some(),
            std::mem::take(&mut asked),
        )
    };

    for bad in [
        &good[..good.len() - 1],
        &[],
        &[1; 40],
        &vec![0; MAX_REQUEST + 1],
    ] {
        assert_eq!(say(bad, limits, now), (Status::Bad, true, false, 0));
    }
    let wrong = encode(&[9; 16], &Ask::Overview).unwrap();
    assert_eq!(say(&wrong, limits, now), (Status::NoKey, true, false, 0));
    assert!(lock(&rig.shared.notices).is_empty());

    // The user is asked once, however often the AI does.
    for _ in 0..3 {
        assert_eq!(say(&good, limits, now), (Status::Wait, true, true, 1));
    }
    let asks = Notice::AiAsks("Claude Desktop".into());
    assert_eq!(*lock(&rig.shared.notices), std::slice::from_ref(&asks));
    decide::allow(&rig.shared, id);
    for _ in 3..PER_MINUTE {
        assert_eq!(say(&good, limits, now), (Status::Ok, false, true, 1));
    }
    // Once in the log, and then no more.
    assert_eq!(say(&good, limits, now), (Status::Busy, true, true, 0));
    assert_eq!(say(&good, limits, now), (Status::Busy, true, false, 0));
    // Another client has its own rate.
    let (other, _) = rig.client(Some(somebody()));
    let other = encode(&other, &Ask::Overview).unwrap();
    assert_eq!(say(&other, limits, now).0, Status::Ok);
    let later = now + Duration::from_secs(61);
    assert_eq!(say(&good, limits, later), (Status::Ok, false, true, 1));

    decide::refuse(&rig.shared, id);
    assert_eq!(say(&good, limits, later), (Status::Refused, true, true, 0));
    decide::allow(&rig.shared, id);
    rig.set(ON, "0");
    assert_eq!(say(&good, limits, later), (Status::Refused, true, true, 0));
    rig.set(ON, "1");
    assert_eq!(say(&good, limits, later).0, Status::Ok);

    // Another program with the same key: the user is asked again.
    let (status, ..) = reply(&view, limits, &good, later, || {
        Some(Caller {
            path: r"C:\Users\me\claude.exe".into(),
            signer: None,
            sha256: Some([1; 32]),
        })
    });
    assert_eq!(status, Status::Wait);
    assert_eq!(*lock(&rig.shared.notices), [asks.clone(), asks]);
    // Nobody knows who it is: no answer, and no question to the user.
    let (status, ..) = reply(&view, limits, &good, later, || None);
    assert_eq!(status, Status::Failed);
}

/// The user changes their mind while an answer is being made.
#[test]
fn a_decision_counts_in_the_middle_of_a_question() {
    let rig = Rig::new("middle");
    let view = View::new(rig.shared.clone());
    let app = rig.app();
    let removes: fn(&Arc<Shared>, i64) = decide::remove;
    let off: fn(&Arc<Shared>, i64) = |shared, _| {
        lock(&shared.settings).insert(ON.into(), "0".into());
    };
    for change in [removes, decide::refuse, off] {
        for ask in [flag(About::App(app)), Ask::App { id: app, days: 30 }] {
            lock(&rig.shared.settings).insert(ON.into(), "1".into());
            let (key, id) = rig.client(Some(somebody()));
            let shared = rig.shared.clone();
            let bytes = encode(&key, &ask).unwrap();
            let limits = &mut Limits::default();
            let (status, json, _) = reply(&view, limits, &bytes, Instant::now(), || {
                let later = shared.clone();
                shared.write_db(Box::new(move |_| {
                    // `came` is waiting behind this by then, and the change gets behind that.
                    sleep(MS(300));
                    change(&later, id);
                    Ok(Reply::Done)
                }));
                Some(somebody())
            });
            assert_eq!((status, json.as_str()), (Status::Refused, ""), "{ask:?}");
        }
    }
    assert_eq!(rig.db(flags::list), []);
}

#[test]
fn without_a_history_nobody_gets_an_answer() {
    let shared = Shared::new(None);
    lock(&shared.settings).insert(ON.into(), "1".into());
    let got = ask_for(
        &View::new(shared),
        &mut Limits::default(),
        &[1; 16],
        &Ask::Overview,
    );
    assert_eq!(got, (Status::Failed, String::new()));
}

fn switch(rights: fn() -> Result<String, Access>) -> &'static Switch {
    Box::leak(Box::new(Switch {
        running: Mutex::new(None),
        name: Box::leak(new_name().into_boxed_str()),
        rights,
    }))
}

fn own() -> &'static Switch {
    switch(|| Ok(test_rights()))
}

fn send(name: &str, bytes: &[u8]) -> Result<Vec<u8>, pipe::Absent> {
    talk(name, bytes, Who::Other, Duration::from_secs(45))
}

fn status(name: &str, bytes: &[u8]) -> Option<Status> {
    let answer = send(name, bytes).ok()?;
    decode_answer(&answer).map(|a| a.0)
}

#[test]
fn off_means_no_pipe_and_no_thread() {
    let rig = Rig::new("switch");
    let s = own();
    let free = || pipe::Server::open(s.name, &test_rights()).is_ok();
    let holders = Arc::strong_count(&rig.shared);
    let ended = || {
        let began = Instant::now();
        // The thread has a `Shared` of its own.
        while Arc::strong_count(&rig.shared) > holders {
            assert!(began.elapsed() < Duration::from_secs(5));
            sleep(MS(5));
        }
    };
    let nobody = encode(&[9; 16], &Ask::Overview).unwrap();
    rig.set(ON, "0");
    s.follow(&rig.shared);
    assert_eq!(*lock(&rig.shared.ai_access), Access::Off);
    assert_eq!(Arc::strong_count(&rig.shared), holders);
    assert!(free());

    // On and off as quickly as one can click, also after the restart of the program inside the
    // process, which has a new `Shared`.
    for _ in 0..3 {
        for on in ["1", "0", "1"] {
            rig.set(ON, on);
            s.follow(&rig.shared);
            s.follow(&rig.shared);
        }
        rig.until(Access::On);
        assert_eq!(status(s.name, &nobody), Some(Status::NoKey));
        let began = Instant::now();
        assert!(s.stop(END));
        assert!(began.elapsed() < END);
        ended();
        assert!(free());
        assert!(s.stop(END)); // nothing to stop
    }

    // Somebody else has the name.
    let other = pipe::Server::open(s.name, &test_rights()).unwrap();
    let gen = rig.shared.flags_gen.load(Relaxed);
    s.follow(&rig.shared);
    rig.until(Access::Taken);
    // The panel looks again when this has changed.
    assert_ne!(rig.shared.flags_gen.load(Relaxed), gen);
    drop(other);
    rig.until(Access::On);
    rig.set(ON, "0");
    s.follow(&rig.shared);
    assert_eq!(*lock(&rig.shared.ai_access), Access::Off);
    ended();
    assert!(free());
}

/// The administrator whose password started us is not the one who works here.
#[test]
fn not_available_for_another_user() {
    let rig = Rig::new("other-user");
    let s = switch(|| Err(Access::OtherUser));
    s.follow(&rig.shared);
    rig.until(Access::OtherUser);
    assert!(Access::OtherUser
        .trouble()
        .unwrap()
        .contains("another account"));
    s.follow(&rig.shared); // no second try
    assert!(pipe::Server::open(s.name, &test_rights()).is_ok());
    assert!(s.stop(END));
}

/// Not a test of its own: what the child processes do. Does nothing when run directly.
#[test]
#[ignore = "helper run by the other tests in a child process"]
fn child() {
    let Ok(job) = std::env::var(CHILD_VAR) else {
        return;
    };
    let (mode, name) = job.split_once('|').unwrap();
    match mode {
        "translate" => assert_eq!(mcp::run_with(&|bytes| send(name, bytes)), 0),
        // At the real pipe, without administrator rights: the key is known to nobody.
        "real" => {
            let nobody = encode(&[9; 16], &Ask::Overview).unwrap();
            let answer = pipe::ask(name, &nobody).unwrap();
            assert_eq!(decode_answer(&answer), Some((Status::NoKey, "")));
        }
        "hammer" => {
            let (name, key) = name.split_once('|').unwrap();
            let key = u128::from_str_radix(key, 16).unwrap().to_be_bytes();
            let bytes = encode(&key, &Ask::App { id: 1, days: 30 }).unwrap();
            let began = Instant::now();
            let mut got = [0; Status::ALL.len()];
            while began.elapsed() < Duration::from_secs(60) {
                got[status(name, &bytes).unwrap() as usize] += 1;
            }
            println!("answers by status: {got:?}");
        }
        other => panic!("unknown mode {other}"),
    }
}

fn child_command(job: &str) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "ai::tests::child", "--ignored", "--nocapture"])
        .env(CHILD_VAR, job)
        .creation_flags(CREATE_NO_WINDOW.0);
    c
}

/// A real translator in a process of its own, as an AI client has it.
struct Translator {
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
}

impl Translator {
    fn new(name: &str, key: &[u8; 16]) -> Translator {
        let key: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let mut child = child_command(&format!("translate|{name}"))
            .env(mcp::KEY_VARIABLE, key)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (to, from) = (child.stdin.take(), child.stdout.take().unwrap());
        let mut t = Translator {
            child,
            to,
            from: BufReader::new(from),
        };
        let hello = t.say(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        );
        assert!(hello.contains("serverInfo"), "{hello}");
        t
    }

    fn say(&mut self, line: &str) -> String {
        writeln!(self.to.as_mut().unwrap(), "{line}").unwrap();
        loop {
            let mut line = String::new();
            assert!(self.from.read_line(&mut line).unwrap() > 0, "it has ended");
            // The test harness of the child writes to the same place.
            if let Some(at) = line.find('{') {
                return line.split_off(at);
            }
        }
    }

    /// The text of the answer, and whether it is an error.
    fn call(&mut self, tool: &str, args: &str) -> (bool, String) {
        let answer = self.say(&format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#
        ));
        let error = answer.contains(r#""isError":true"#);
        assert!(error || answer.contains(r#""isError":false"#), "{answer}");
        (error, answer.replace("\\\"", "\""))
    }

    #[track_caller]
    fn fails(&mut self, tool: &str, args: &str, why: &str) {
        let (error, text) = self.call(tool, args);
        assert!(error && text.contains(why), "{text}");
    }

    #[track_caller]
    fn works(&mut self, tool: &str, args: &str, what: &str) {
        let (error, text) = self.call(tool, args);
        assert!(!error && text.contains(what), "{text}");
    }

    fn end(mut self) {
        self.to = None;
        assert!(self.child.wait().unwrap().success());
    }
}

/// Added, not allowed yet, allowed, looked, flagged, kept, not flagged again, switched off and on,
/// taken back, removed: with everything as it is but the name and the owner of the pipe.
#[test]
fn the_whole_way() {
    let rig = Rig::new("way");
    let app = rig.app();
    let s = own();
    s.follow(&rig.shared);
    rig.until(Access::On);
    let (key, id) = rig.client(None);
    let mut ai = Translator::new(s.name, &key);

    for _ in 0..2 {
        ai.fails("overview", "{}", "has not allowed this AI yet");
    }
    assert_eq!(
        *lock(&rig.shared.notices),
        [Notice::AiAsks("Claude Desktop".into())]
    );
    // The user sees which program it is: the one that has started the translator, so this one.
    let client = rig.db(clients::list).remove(0);
    let path = std::env::current_exe().unwrap();
    assert!(client
        .path
        .unwrap()
        .eq_ignore_ascii_case(path.to_str().unwrap()));
    assert!(client.sha256.is_some());
    decide::allow(&rig.shared, id);

    ai.works("overview", "{}", "running_apps");
    ai.works(
        "apps",
        r#"{"search":"strange"}"#,
        &format!("\"id\":\"app-{app}\""),
    );
    let note = format!(
        r#"{{"about":"app-{app}","level":"suspicious","reason":"No signature.","suggest":"end"}}"#
    );
    ai.works("flag", &note, "\"flag\":\"flag-1\"");
    assert!(lock(&rig.shared.notices).contains(&Notice::Flags(1)));
    assert_eq!(rig.shared.flags_waiting.load(Relaxed), 1);
    ai.works("flag", &note, "waiting already");
    let stored = rig.db(flags::list).remove(0);
    assert_eq!(
        (stored.suggest, stored.state),
        (Suggest::End, FlagState::Waiting)
    );
    decide::flag(&rig.shared, stored.id, FlagState::Kept, None);
    ai.works("flag", &note, "decided to keep this");
    ai.works("flags", "{}", "\"state\":\"kept\"");
    assert_eq!(rig.shared.flags_waiting.load(Relaxed), 0);
    // What the AI would do stays a word.
    assert!(rig.control.try_recv().is_err());

    // The same translator goes on after the switch, as after a restart of the program.
    rig.set(ON, "0");
    s.follow(&rig.shared);
    ai.fails("overview", "{}", "Task Control is not running");
    rig.set(ON, "1");
    s.follow(&rig.shared);
    rig.until(Access::On);
    ai.works("overview", "{}", "running_apps");
    decide::refuse(&rig.shared, id);
    ai.fails("overview", "{}", "does not allow this AI");
    decide::remove(&rig.shared, id);
    ai.fails("overview", "{}", "did not accept this AI's key");
    ai.end();
    assert!(s.stop(END));

    let (look, note) = (Ask::Overview.tag(), flag(About::App(1)).tag());
    let (apps, own) = (1, 7);
    assert_eq!(
        rig.log(),
        [
            (look, Status::Wait),
            (look, Status::Wait),
            (look, Status::Ok),
            (apps, Status::Ok),
            (note, Status::Ok),
            (note, Status::Ok),
            (note, Status::Ok),
            (own, Status::Ok),
            (look, Status::Ok),
            (look, Status::Refused),
        ]
    );
}

/// The switch as the program has it: the rights are real, and the asker has none.
#[test]
#[ignore = "needs admin"]
fn admin_the_real_switch() {
    let rig = Rig::new("admin");
    // The name is that of the tests. A build machine may have nobody signed in.
    let s = switch(|| pipe::rights().ok_or(Access::Failed));
    s.follow(&rig.shared);
    rig.until(Access::On);
    if !pipe::tests::from_network() {
        let code = run_child_unelevated("ai::tests::child", &format!("real|{}", s.name));
        assert_eq!(code, 0);
    }
    assert!(s.stop(END));
}

/// Processor time of this process so far.
fn cpu() -> Duration {
    let mut t = [FILETIME::default(); 4];
    let [a, b, kernel, user] = &mut t;
    unsafe { GetProcessTimes(GetCurrentProcess(), a, b, kernel, user) }.unwrap();
    let ticks = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    Duration::from_nanos((ticks(t[2]) + ticks(t[3])) * 100)
}

/// A month of 120 apps, 5,000 apps in all, and an AI that asks the dearest question for a minute
/// as fast as it can, while the window reads what it reads for each picture.
#[test]
#[ignore = "takes over a minute; prints costs"]
fn measure_full_speed() {
    let rig = Rig::new("speed");
    rig.app();
    for i in 2..5000 {
        lock(&rig.shared.apps).intern(&format!(r"C:\Program Files\App {i}\app.exe"));
    }
    let entries: Vec<_> = (1..=120)
        .map(|id| Entry {
            id,
            mask: 0xff,
            ..Entry::default()
        })
        .collect();
    let blob = pack::encode(&entries, true);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        / 300
        * 300;
    rig.db(move |db| {
        db.execute_batch("BEGIN")?;
        for i in 0..8640 {
            let row = rusqlite::params![now - i * 300, blob];
            db.execute("INSERT INTO m5(t,n,dev,apps) VALUES(?1,300,x'',?2)", row)?;
        }
        db.execute_batch("COMMIT")
    });
    let (key, id) = rig.client(None);
    let s = own();
    let line = |what: &str, began: Duration, secs: f64| {
        let used = (cpu() - began).as_secs_f64();
        println!(
            "{what}: {:.2}% of one core, {:.2} MB private",
            used * 100.0 / secs,
            mb(memory().private)
        );
    };
    let began = cpu();
    sleep(Duration::from_secs(5));
    line("off", began, 5.0);
    s.follow(&rig.shared);
    rig.until(Access::On);
    let began = cpu();
    sleep(Duration::from_secs(5));
    line("on, nobody asks", began, 5.0);

    let job = format!("hammer|{}|{:032x}", s.name, u128::from_be_bytes(key));
    let mut child = child_command(&job).spawn().unwrap();
    let (began, start) = (cpu(), Instant::now());
    let (mut locks, mut reads, mut peak) = (Vec::new(), Vec::new(), 0.0f64);
    let mut allowed = false;
    while child.try_wait().unwrap().is_none() {
        let at = Instant::now();
        drop((
            lock(&rig.shared.live),
            lock(&rig.shared.apps),
            lock(&rig.shared.settings),
        ));
        locks.push(at.elapsed().as_secs_f64() * 1e3);
        if locks.len() % 6 == 0 {
            let at = Instant::now();
            rig.db(|_| Ok(()));
            reads.push(at.elapsed().as_secs_f64() * 1e3);
            peak = peak.max(mb(memory().private));
        }
        if !allowed && rig.db(clients::list)[0].path.is_some() {
            decide::allow(&rig.shared, id);
            allowed = true;
        }
        sleep(MS(16));
    }
    line("asked at full speed", began, start.elapsed().as_secs_f64());
    for (what, mut all) in [
        ("locks of a picture", locks),
        ("a read of the window", reads),
    ] {
        all.sort_by(f64::total_cmp);
        let at = |p: usize| all[(all.len() * p / 100).min(all.len() - 1)];
        println!(
            "{what}: median {:.3} ms, 99% {:.3} ms, longest {:.3} ms",
            at(50),
            at(99),
            at(100)
        );
    }
    println!("peak {peak:.2} MB; in the log: {}", rig.log().len());
    let began = Instant::now();
    assert!(s.stop(END));
    println!("ended in {:?}", began.elapsed());
}
