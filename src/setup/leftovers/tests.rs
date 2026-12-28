use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::process::Command;

use super::*;

/// A new folder in the temp folder, gone at the end.
struct Temp(PathBuf);

impl Temp {
    fn new(test: &str) -> Temp {
        let name = format!("taskcontrol-left-{test}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        Temp(dir)
    }

    fn put(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, name).unwrap();
        path
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn link(from: &Path, to: &Path) {
    let mut c = Command::new("cmd");
    let made = c.args(["/c", "mklink", "/J"]).args([from, to]).output();
    assert!(made.unwrap().status.success());
}

/// Fails on purpose when a source file writes something more or less than when `TRACES` was last
/// compared with it. Then: if the new place stays on the PC, it needs a line in `TRACES` and, for a
/// file, a name in `data_files`. After that, correct the number here.
#[test]
fn every_place_that_is_written_is_in_the_table() {
    const WRITES: &[&str] = &[
        "fs::write(",
        "File::create",
        "create_new(",
        ".write(true)",
        ".append(true)",
        "create_dir",
        "CreateDirectoryW(",
        "FILE_GENERIC_WRITE",
        "GENERIC_WRITE.",
        "MoveFileExW(",
        "fs::rename(",
        "fs::copy(",
        "VACUUM INTO",
        "Connection::open(",
        ".Save(",
        "reg::create(",
        "reg::set_",
        "reg::rename(",
        "RegCreateKeyExW(",
        "RegSetValueExW(",
        "RegRenameKey(",
        ".RegisterTask(",
        ".rules.Add(",
        "StartTraceW(",
        "SetupCopyOEMInfW(",
        "UpdateDriverForPlugAndPlayDevicesW(",
        "CreateServiceW(",
        "temp_dir(",
    ];
    // File, number of lines that write.
    const KNOWN: &[(&str, usize)] = &[
        ("app.rs", 1),
        ("block.rs", 14),
        ("db.rs", 11),
        ("dump.rs", 4),
        ("etw.rs", 2),
        ("frames/probe.rs", 1),
        ("measure.rs", 1),
        ("place.rs", 12),
        ("reg.rs", 3),
        ("sensors/driver.rs", 6),
        ("setup.rs", 15),
        ("setup/leftovers.rs", 1),
        ("setup/task.rs", 1),
        ("setup/taskmgr.rs", 4),
        ("single.rs", 3),
        ("system/pagefile.rs", 1),
        ("system/startup.rs", 3),
        ("uninstall/keys.rs", 2),
        ("uninstall/remove.rs", 2),
        ("uninstall/run.rs", 1),
        ("update.rs", 2),
        ("update/load.rs", 2),
    ];
    // These leave nothing of ours.
    const NOT_OURS: &[&str] = &[
        "reg.rs",             // what the others call
        "system/startup.rs",  // the user's choice for other programs, in the settings of Windows
        "system/pagefile.rs", // the user's choice for Windows, which stays
        "setup/leftovers.rs", // asks Windows to delete at the restart
        "uninstall/keys.rs",  // puts back what other programs had
        "uninstall/run.rs",   // only asks where Temp is
    ];
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tests.rs") {
                files.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut wrong = Vec::new();
    for path in files {
        let name = path.strip_prefix(&root).unwrap().display().to_string();
        let name = name.replace('\\', "/");
        let text = fs::read_to_string(&path).unwrap();
        let (mut count, mut in_test) = (0, false);
        for line in text.lines() {
            // An item for tests, from the attribute at the left edge up to its end there.
            in_test |= line == "#[cfg(test)]";
            let code = !in_test && !line.trim_start().starts_with("//");
            count += usize::from(code && WRITES.iter().any(|w| line.contains(w)));
            let item = line.starts_with(|c: char| c.is_ascii_lowercase());
            let end = line == "}" || line == "};" || (item && line.ends_with(';'));
            in_test &= !end;
        }
        let known = KNOWN.iter().find(|k| k.0 == name).map_or(0, |k| k.1);
        let placed = TRACES.iter().any(|t| t.writers.contains(&&*name));
        if count != known || (count > 0 && !placed && !NOT_OURS.contains(&&*name)) {
            wrong.push(format!(
                "(\"{name}\", {count}), known: {known}, in TRACES: {placed}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn only_our_own_names_are_ours() {
    for name in [
        "history.db",
        "history.db-wal",
        "history.db-shm",
        "history.db-journal",
        "history.damaged-20261226-101500.db",
        "history.damaged-20261226-101500-2.db-wal",
        "history.v1.bak",
        "crash.log",
        "measure.log",
        "frames.log",
        "lock",
    ] {
        assert_eq!(kind_of_history(name), Some(HISTORY), "{name}");
    }
    for name in ["history.v1.tmp", "history.v12.tmp-journal"] {
        assert_eq!(kind_of_history(name), Some(TEMPORARY), "{name}");
    }
    for name in [
        "",
        "-wal",
        "history",
        "history.db.old",
        "my history.db",
        "history.damaged-.db",
        "history.damaged-mine.db",
        "history.v1.txt",
        "history.v.bak",
        "history.vx.bak",
        "notes.txt",
        "shown",
    ] {
        assert_eq!(kind_of_history(name), None, "{name}");
    }
    for name in [
        "a.exe-7-20261228-010203.dmp",
        "a-b-c.exe-7-20261228-010203.dmp",
    ] {
        assert_eq!(kind_of_dump(name), Some(DUMPS), "{name}");
        assert_eq!(kind_of_dump(&format!("{name}.part")), Some(TEMPORARY));
    }
    for name in [
        "a.dmp",
        "a.exe-7-20261228.dmp",
        "-7-20261228-010203.dmp",
        "a.exe-x-20261228-010203.dmp",
        "a.exe-7-20261228-010203.txt",
        "a.exe-7-20261228-010203.part",
    ] {
        assert_eq!(kind_of_dump(name), None, "{name}");
    }
}

/// The registry entries of apps that were uninstalled go with the data, and nothing else there.
#[test]
fn saved_entries_belong_to_the_data() {
    let dir = Temp::new("removed");
    dir.put("history.db");
    dir.put(r"removed\1700000000 1.reg");
    assert_eq!(data_files(&dir.0).unwrap().len(), 2);
    assert_eq!(not_ours(&dir.0, true), None);
    dir.put(r"removed\mine.reg");
    assert!(not_ours(&dir.0, true).is_some_and(|why| why.contains("mine.reg")));
    assert!(delete_files(&dir.0, &mut |p| panic!("{p:?} is in use")).is_empty());
    let left: Vec<_> = fs::read_dir(dir.0.join("removed"))
        .unwrap()
        .flatten()
        .collect();
    assert!(left.len() == 1 && left[0].file_name() == "mine.reg");
}

/// The names come from `db` itself here, so that a new one cannot be forgotten above.
#[test]
fn knows_every_file_of_the_database() {
    let dir = Temp::new("db");
    dir.put("history.db"); // damaged: this text is no database
    let (db, _) = crate::db::open(&dir.0).unwrap();
    let names = || -> Vec<String> {
        let files = fs::read_dir(&dir.0).unwrap();
        files
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    let all = names();
    assert!(
        all.len() >= 3 && all.iter().any(|n| n.contains("damaged")),
        "{all:?}"
    );
    for name in &all {
        assert!(kind_of_history(name).is_some(), "{name}");
    }
    drop(db);
    assert!(delete_files(&dir.0, &mut |p| panic!("{p:?} is in use")).is_empty());
    assert!(names().is_empty());
}

#[test]
fn deletes_ours_and_leaves_the_rest() {
    let (dir, outside) = (Temp::new("ours"), Temp::new("outside"));
    let ours = [
        "history.db",
        "history.v1.tmp",
        "lock",
        r"dumps\a.exe-7-20261228-010203.dmp",
        r"dumps\a.exe-7-20261228-010203.dmp.part",
        r"driver\PawnIO.sys",
    ]
    .map(|n| dir.put(n));
    let others = ["notes.txt", r"dumps\mine.dmp", r"else\history.db"].map(|n| dir.put(n));
    let files = data_files(&dir.0).unwrap();
    assert_eq!(files.len(), ours.len());
    let size: u64 = files.iter().map(|f| f.bytes).sum();
    assert_eq!(
        size,
        ours.iter().map(|p| fs::metadata(p).unwrap().len()).sum()
    );

    let never = &mut |p: &Path| panic!("{p:?} is in use");
    assert!(delete_files(&dir.0, never).is_empty());
    assert!(ours.iter().all(|p| !p.exists()) && others.iter().all(|p| p.exists()));
    let mut waiting = Vec::new();
    let no = |_: &Path| -> Done { panic!("nothing waits") };
    assert!(!remove_folder(&dir.0, &mut waiting, &no));
    assert!(!dir.0.join("driver").exists() && dir.0.join("dumps").exists());

    // Again, and with a link in the place of a folder and of a file.
    fs::remove_dir_all(dir.0.join("dumps")).unwrap();
    let kept = outside.put("a.exe-7-20261228-010203.dmp");
    link(&dir.0.join("dumps"), &outside.0);
    link(&dir.0.join("history.db"), &outside.0);
    assert!(data_files(&dir.0).unwrap().is_empty());
    assert!(delete_files(&dir.0, never).is_empty() && kept.exists());
    assert!(!remove_folder(&dir.0, &mut waiting, &no) && kept.exists());
    fs::remove_dir(dir.0.join("history.db")).unwrap();

    fs::remove_dir(dir.0.join("dumps")).unwrap();

    // Only ours: the folder goes too, and a folder that is gone is fine.
    for path in [&others[0], &others[2]] {
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir.0.join("else")).unwrap();
    assert!(remove_folder(&dir.0, &mut waiting, &no) && !dir.0.exists());
    assert!(remove_folder(&dir.0, &mut waiting, &no) && waiting.is_empty());
    assert!(delete_files(&dir.0, never).is_empty());
    assert_eq!(delete_data(&dir.0, &mut waiting), Ok(None));
}

#[test]
fn what_is_in_use_waits_for_the_restart() {
    let dir = Temp::new("in-use");
    let (held, free) = (
        dir.put(r"dumps\a.exe-7-20261228-010203.dmp"),
        dir.put("lock"),
    );
    let open = OpenOptions::new().read(true).share_mode(3).open(&held);
    let _open = open.unwrap();
    let mut asked = Vec::new();
    let left = delete_files(&dir.0, &mut |p| {
        asked.push(p.display().to_string());
        Ok(())
    });
    assert!(left.is_empty() && !free.exists());
    assert_eq!(asked, [held.display().to_string()]);

    // Not in this order, Windows would find the folders full.
    let mut waiting = asked;
    assert!(remove_folder(&dir.0, &mut waiting, &|_| Ok(())));
    let folders = [&dir.0.join("dumps"), &dir.0].map(|d| d.display().to_string());
    assert_eq!(waiting[1..], folders);

    // Windows refuses: it is named.
    let left = delete_files(&dir.0, &mut |_| Err("No.".into()));
    assert!(left.len() == 1 && left[0].contains(&*held.display().to_string()));
    // A file of somebody else: the folder is not asked for.
    dir.put("notes.txt");
    waiting.truncate(1);
    assert!(!remove_folder(&dir.0, &mut waiting, &|_| Ok(())));
    assert_eq!(waiting.len(), 2);
}

/// Without the rights that we give our folder, it is not ours.
#[test]
fn data_in_a_foreign_folder_stays() {
    let (dir, place) = (Temp::new("foreign"), Temp::new("link"));
    let file = dir.put("history.db");
    let to = place.0.join("data");
    link(&to, &dir.0);
    let mut waiting = Vec::new();
    for path in [&dir.0, &to] {
        let e = delete_data(path, &mut waiting).unwrap_err();
        assert!(e.contains(&*path.display().to_string()), "{e}");
    }
    assert!(file.exists() && waiting.is_empty());
    fs::remove_dir(to).unwrap();
}

#[test]
fn only_reports_about_our_program_go() {
    let base = Temp::new("reports");
    let own = std::env::current_exe().unwrap().display().to_string();
    let report = |queue: usize, name: &str, app: &str| {
        let dir = format!(r"{}\{name}", REPORTS[queue]);
        base.put(&format!(r"{dir}\memory.hdmp"));
        let text = format!("\u{feff}Version=1\r\nAppPath={app}\r\nAppName=x\r\n");
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(base.0.join(&dir).join("Report.wer"), bytes).unwrap();
        base.0.join(dir)
    };
    let mut ours = vec![
        report(0, "AppCrash_taskcontrol.exe_1_2", EXE),
        report(1, "AppHang_TaskControl.exe_3_4", &own),
    ];
    let others = [
        report(0, "AppCrash_taskcontrol.exe_5", r"C:\Other\taskcontrol.exe"),
        report(0, "AppCrash_explorer.exe_6", EXE),
    ];
    let mut found = reports_in(&base.0);
    found.sort();
    ours.sort();
    assert_eq!(found, ours);
    assert!(size_of_files(&ours[0]) > 0);

    // Through a link nothing is found, and nothing would be deleted.
    let to = base.0.join(REPORTS[0]).join("AppCrash_taskcontrol.exe_7");
    link(&to, &ours[0]);
    assert_eq!(reports_in(&base.0).len(), 2);
    assert!(delete_report(&to).is_err() && delete_report(&others[0]).is_err());
    assert!(ours[0].join("Report.wer").exists());
    fs::remove_dir(&to).unwrap();
    for dir in &ours {
        delete_report(dir).unwrap();
        assert!(!dir.exists());
    }
    assert!(others.iter().all(|d| d.join("memory.hdmp").exists()));
}

#[test]
fn data_that_waits_for_the_restart_is_seen() {
    let dir = r"C:\ProgramData\Task Control";
    let list = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    for path in [
        r"\??\C:\ProgramData\Task Control\history.db",
        r"\??\c:\programdata\task control",
        r"*1\??\C:\ProgramData\Task Control\dumps\a.dmp",
    ] {
        assert!(
            waits_in(&list(&[r"\??\C:\x.tmp", "", path, ""]), dir),
            "{path}"
        );
    }
    for path in [
        "",
        r"\??\C:\ProgramData\Task Control Center\history.db",
        r"\??\C:\ProgramData",
        r"\??\D:\C:\ProgramData\Task Control\history.db",
    ] {
        assert!(!waits_in(&list(&[path]), dir), "{path}");
    }
    // Only reads: this PC has the list or not, both are fine.
    data_waits().unwrap();
}
