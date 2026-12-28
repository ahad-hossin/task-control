//! What the code that serves the AI may name. It can act only through something it can name, so
//! this list is the promise that it does not.
//!
//! Whoever adds a line here gives the AI that much more. Never one with which something on the PC
//! is ended, started, changed or deleted, and never `Shared` or a sender outside of `view.rs`.

use std::collections::{BTreeMap, BTreeSet};

/// The files between the pipe and the answer, with all of our own and of Windows they may name.
const FILES: [(&str, &str, &str); 8] = [
    ("wire.rs", include_str!("../wire.rs"), WIRE),
    ("serve.rs", include_str!("../serve.rs"), SERVE),
    ("view.rs", include_str!("../view.rs"), VIEW),
    ("net.rs", include_str!("../net.rs"), NET),
    ("json.rs", include_str!("../json.rs"), JSON),
    ("flags.rs", include_str!("../flags.rs"), FLAGS),
    ("clients.rs", include_str!("../clients.rs"), CLIENTS),
    ("pipe.rs", include_str!("../pipe.rs"), PIPE),
];

const WIRE: &str = "
    crate::ai: About FlagState Level NewFlag Suggest
    crate::events: Group
";
const SERVE: &str = "
    crate::ai: About ClientState
    crate::ai::pipe: Caller Conn Server Stop
    crate::ai::view: View
    crate::ai::wire: Ask Status decode encode_answer
    crate::lang: english
";
const VIEW: &str = "
    crate::ai: About Client ClientState Flag FlagState Level NewFlag Subject Suggest
    crate::ai::clients: by_key came key_hash list log
    crate::ai::flags: No add count_waiting list
    crate::ai::json: Obj Page Pc shown
    crate::ai::net: Conn list
    crate::ai::pipe: Caller
    crate::ai::wire: Status
    crate::apps: AppMeta fold is_file_path runs_others
    crate::control: guard_of
    crate::events: Group Kind
    crate::events::system: HOSTS_LINES
    crate::events::store: Filter Stored one page
    crate::facts: Sign content
    crate::model: A_CPU A_DISK_R A_DISK_W A_GPU A_MEM A_NET_RX A_NET_TX ProcKey ProcNow S_CPU S_GPU S_MEM S_MEM_TOTAL
    crate::pack: decode
    crate::recorder: Notice Reply Shared lock
    crate::reg: Root text
    crate::sample::nt: command_line
    crate::system::services: Care Run Service full list service_dll
    crate::system::startup: Item Source file_of list
    rusqlite: Connection OptionalExtension Result
    std::io: ErrorKind
    std::net: IpAddr
    windows::Win32::Foundation: FILETIME
    windows::Win32::Security::Cryptography: BCRYPT_SHA256_ALG_HANDLE BCryptHash
    windows::Win32::System::Threading: GetProcessTimes OpenProcess PROCESS_QUERY_LIMITED_INFORMATION
    windows::core: Owned
";
const NET: &str = "
    std::net: IpAddr Ipv4Addr Ipv6Addr SocketAddr SocketAddrV6
    windows::Win32::Foundation: ERROR_INSUFFICIENT_BUFFER NO_ERROR WIN32_ERROR
    windows::Win32::NetworkManagement::IpHelper: GetExtendedTcpTable GetExtendedUdpTable MIB_TCP6ROW_OWNER_PID MIB_TCPROW_OWNER_PID MIB_UDP6ROW_OWNER_PID MIB_UDPROW_OWNER_PID TCP_TABLE_OWNER_PID_ALL UDP_TABLE_OWNER_PID
    windows::core: Result
";
const JSON: &str = "
    crate::apps: clean
    crate::reg: Root subkeys text
    std::env: var
    std::net: IpAddr
    windows::Win32::Storage::FileSystem: GetShortPathNameW
    windows::core: HSTRING
";
const FLAGS: &str = "
    crate::ai: About Flag FlagState Level NewFlag Subject Suggest
    crate::apps: clean
    rusqlite: Connection Result Row params
";
const CLIENTS: &str = "
    crate::ai: Client ClientState
    crate::ai::pipe: Caller
    crate::ai::wire: Status
    crate::apps: clean
    rusqlite: Connection Result Row params
    windows::Win32::Security::Cryptography: BCRYPT_SHA256_ALG_HANDLE BCryptHash
";
const PIPE: &str = "
    crate::ai::wire: MAX_ANSWER MAX_REQUEST Status encode_answer
    crate::facts: Sign read
    crate::model: ProcKey
    crate::open: local
    crate::sample::nt: ProcRaw Snapshot
    crate::setup: EXE name
    crate::single: SHOW_EVENT Sd Who describe_handle real_path running user_sid wide
    extern: ConnectNamedPipe CreateNamedPipeW DisconnectNamedPipe GetNamedPipeClientProcessId WaitNamedPipeW
    std::os::windows::io: AsRawHandle
    std::process: id
    std::thread: Builder sleep
    windows::Win32::Foundation: ERROR_BROKEN_PIPE ERROR_FILE_NOT_FOUND ERROR_IO_PENDING ERROR_NO_DATA ERROR_PIPE_BUSY ERROR_PIPE_CONNECTED ERROR_PIPE_NOT_CONNECTED FILETIME GetLastError HANDLE WAIT_OBJECT_0 WAIT_TIMEOUT WIN32_ERROR
    windows::Win32::Security: SECURITY_ATTRIBUTES
    windows::Win32::Security::Authorization: SE_KERNEL_OBJECT
    windows::Win32::Storage::FileSystem: CreateFileW FILE_FLAG_FIRST_PIPE_INSTANCE FILE_FLAG_OVERLAPPED FILE_SHARE_NONE FILE_SHARE_READ GetLongPathNameW OPEN_EXISTING PIPE_ACCESS_DUPLEX ReadFile SECURITY_IDENTIFICATION SECURITY_SQOS_PRESENT WriteFile
    windows::Win32::System::IO: CancelIoEx GetOverlappedResult OVERLAPPED
    windows::Win32::System::RemoteDesktop: ProcessIdToSessionId
    windows::Win32::System::SystemInformation: GetSystemDirectoryW GetSystemTimeAsFileTime GetSystemWow64DirectoryW
    windows::Win32::System::Threading: CreateEventW GetCurrentProcess GetProcessTimes OpenProcess PROCESS_NAME_WIN32 PROCESS_QUERY_LIMITED_INFORMATION QueryFullProcessImageNameW SetEvent WaitForMultipleObjects
    windows::core: BOOL Error Owned PCWSTR PWSTR Result
";

/// What of `Shared` the view may touch. `write_db` and `notify` have tests of their own below.
const OF_SHARED: [&str; 11] = [
    "activity",
    "apps",
    "clone",
    "flags_gen",
    "flags_waiting",
    "live",
    "notify",
    "paused",
    "rules",
    "settings",
    "write_db",
];

/// What changes a table, and in which file which tables.
const SQL: [&str; 11] = [
    "INSERT", "UPDATE", "DELETE", "REPLACE", "DROP", "ALTER", "CREATE", "ATTACH", "DETACH",
    "VACUUM", "PRAGMA",
];
const CHANGES: [(&str, &[&str]); 2] = [
    ("flags.rs", &["INSERT INTO flag("]),
    (
        "clients.rs",
        &[
            "UPDATE ai_client SET last=",
            "UPDATE ai_client SET state=",
            "INSERT INTO ai_log(",
            "DELETE FROM ai_log WHERE t<",
            "DELETE FROM ai_log WHERE id<=",
        ],
    ),
];

#[derive(Clone, PartialEq, Debug)]
enum Token {
    /// A name, a number or one sign; `::` is one.
    Is(String),
    Text(String),
}

fn sign(t: Option<&Token>) -> &str {
    match t {
        Some(Token::Is(s)) => s,
        _ => "",
    }
}

fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphabetic() || c == '_')
}

/// Rust as a list, without comments.
fn tokens(source: &str) -> Vec<Token> {
    let s: Vec<char> = source.chars().collect();
    let at = |i: usize| s.get(i).copied().unwrap_or('\0');
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            panic!("a block comment, which this test does not read");
        } else if c == '"' {
            let start = i + 1;
            i += 1;
            while at(i) != '"' {
                assert!(i < s.len());
                i += if at(i) == '\\' { 2 } else { 1 };
            }
            out.push(Token::Text(s[start..i].iter().collect()));
            i += 1;
        } else if c == '\'' {
            // A character, or else the name of a lifetime.
            let end = if at(i + 1) == '\\' {
                (i + 3..).find(|&e| at(e) == '\'').unwrap()
            } else {
                i + 2
            };
            i = if at(end) == '\'' { end + 1 } else { i + 1 };
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while at(i).is_alphanumeric() || at(i) == '_' {
                i += 1;
            }
            let word: String = s[start..i].iter().collect();
            let hashes = (i..).take_while(|&e| at(e) == '#').count();
            if matches!(word.as_str(), "r" | "br") && at(i + hashes) == '"' {
                let start = i + hashes + 1;
                let end = (start..)
                    .find(|&e| at(e) == '"' && (1..=hashes).all(|h| at(e + h) == '#'))
                    .unwrap();
                out.push(Token::Text(s[start..end].iter().collect()));
                i = end + 1 + hashes;
            } else {
                assert!(word != "r" || hashes == 0, "a raw name");
                out.push(Token::Is(word));
            }
        } else if c == ':' && at(i + 1) == ':' {
            out.push(Token::Is("::".into()));
            i += 2;
        } else {
            out.push(Token::Is(c.into()));
            i += 1;
        }
    }
    out
}

/// A file without its tests, which must be its last part.
fn without_tests(name: &str, source: &str) -> String {
    let source = source.replace("\r\n", "\n");
    let Some((code, tests)) = source.split_once("#[cfg(test)]\n") else {
        return source;
    };
    let head = tests.lines().next().unwrap();
    assert!(head.ends_with("mod tests {"), "{name}: {head}");
    let (_, after) = tests.split_once("\n}\n").unwrap();
    assert_eq!(after.trim(), "", "{name}: code after the tests");
    code.into()
}

/// The paths of a `use` from `i` on, up to its end, with the names they get here.
fn used(t: &[Token], i: &mut usize, before: &[String], out: &mut BTreeMap<String, String>) {
    let mut path = before.to_vec();
    loop {
        let s = sign(t.get(*i)).to_string();
        *i += 1;
        match s.as_str() {
            "::" => {}
            // Only for the functions of a trait: no new name.
            "as" => {
                assert_eq!(sign(t.get(*i)), "_");
                *i += 1;
            }
            "{" => {
                while sign(t.get(*i)) != "}" {
                    used(t, i, &path, out);
                    if sign(t.get(*i)) == "," {
                        *i += 1;
                    }
                }
                *i += 1;
                return;
            }
            "," | "}" | ";" => {
                *i -= 1;
                if path.last().is_some_and(|p| p == "self") {
                    path.pop();
                }
                let old = out.insert(path.last().unwrap().clone(), path.join("::"));
                assert_eq!(old, None, "used twice");
                return;
            }
            s => {
                assert!(is_name(s) && s != "super", "`{s}` in a `use`");
                path.push(s.into());
            }
        }
    }
}

/// Up to the first type: what follows is a part of it. The modules of Windows look like types.
fn short(path: &str) -> String {
    let parts: Vec<_> = path.split("::").collect();
    let big = |p: &&str| p.starts_with(char::is_uppercase);
    let end = if path.starts_with("windows::Win32::") {
        parts.iter().rposition(big)
    } else {
        parts.iter().position(big)
    };
    parts[..end.map_or(parts.len(), |e| e + 1)].join("::")
}

/// Every path to something outside of the file, in full.
fn names(t: &[Token]) -> BTreeSet<String> {
    let mut uses = BTreeMap::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if sign(t.get(i)) == "use" {
            i += 1;
            used(t, &mut i, &[], &mut uses);
        } else {
            rest.push(t[i].clone());
            i += 1;
        }
    }
    let mut out = BTreeSet::new();
    let mut heads = BTreeSet::new();
    let mut i = 0;
    while i < rest.len() {
        let head = sign(rest.get(i)).to_string();
        i += 1;
        // `pub(super)` names nothing.
        if !is_name(&head) || head == "super" && sign(rest.get(i)) == ")" {
            continue;
        }
        for bad in [
            "super",
            "include",
            "include_bytes",
            "asm",
            "global_asm",
            "macro_rules",
        ] {
            assert_ne!(head, bad);
        }
        if head == "extern" {
            // What Windows has and the crate does not give us.
            assert!(matches!(&rest[i], Token::Text(s) if s == "system"));
            while sign(rest.get(i)) != "}" {
                if sign(rest.get(i)) == "fn" {
                    out.insert(format!("extern::{}", sign(rest.get(i + 1))));
                }
                i += 1;
            }
            continue;
        }
        let mut path = vec![head.clone()];
        while sign(rest.get(i)) == "::" {
            let next = sign(rest.get(i + 1));
            i += 1;
            if !is_name(next) {
                break;
            }
            path.push(next.into());
            i += 1;
        }
        if path.len() < 2 {
            continue;
        }
        heads.insert(head.clone());
        const NUMBERS: [&str; 9] = [
            "char", "u8", "u16", "u32", "u64", "i64", "usize", "u128", "str",
        ];
        if let Some(full) = uses.get(&head) {
            let rest = path.get(1..).unwrap().join("::");
            out.insert(short(&format!("{full}::{rest}")));
        } else if head.starts_with(char::is_lowercase) && !NUMBERS.contains(&head.as_str()) {
            out.insert(short(&path.join("::")));
        }
    }
    // A module is there for what is taken from it, and that is in the list by now.
    let module = |name: &str| name.starts_with(char::is_lowercase) && heads.contains(name);
    out.extend(uses.iter().filter(|u| !module(u.0)).map(|u| short(u.1)));
    // Of the standard library, only what reaches out of the program.
    let far = ["fs", "process", "net", "os", "env", "thread", "io", "path"];
    out.retain(|p| match p.strip_prefix("std::") {
        Some(rest) => far.contains(&rest.split("::").next().unwrap()),
        None => true,
    });
    out
}

/// `a::{b c}` for each line of a list.
fn listed(list: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (module, names) = line.split_once(": ").unwrap();
        out.extend(names.split(' ').map(|n| format!("{module}::{n}")));
    }
    out
}

#[test]
fn only_what_is_listed_is_named() {
    let mut wrong = String::new();
    for (file, source, list) in FILES {
        let found = names(&tokens(&without_tests(file, source)));
        let list = listed(list);
        for name in found.difference(&list) {
            wrong += &format!("{file} names {name}\n");
        }
        for name in list.difference(&found) {
            wrong += &format!("{file} does not need {name} any more\n");
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// The list itself, whoever changes it later.
#[test]
fn nothing_that_acts_is_listed() {
    for (file, _, list) in FILES {
        for name in listed(list) {
            let last = name.rsplit("::").next().unwrap();
            let own = name.starts_with("crate::");
            assert!(
                !own || !["ask", "Job", "Verb", "WriterMsg", "SamplerCmd", "Api"].contains(&last),
                "{file}: {name}"
            );
            for bad in [
                "crate::ai::decide",
                "crate::block",
                "crate::db",
                "crate::dump",
                "crate::launch",
                "crate::place",
                "crate::ui",
                "std::process::Command",
            ] {
                assert!(!name.starts_with(bad), "{file}: {name}");
            }
            assert!(name != "crate::recorder::Shared" || file == "view.rs");
        }
    }
}

/// Of `Shared` the view reads a few parts. It writes through one function, which the tables test
/// covers, and cannot hand `Shared` to anything else.
#[test]
fn the_view_does_not_touch_the_rest_of_shared() {
    let source = without_tests("view.rs", include_str!("../view.rs"));
    let t = tokens(&source);
    let count = |s: &str| t.iter().filter(|x| sign(Some(x)) == s).count();
    // In `use`, as the field and as the argument of `new`.
    assert_eq!(count("Shared"), 3);
    assert_eq!(
        (count("write_db"), count("conn"), count("notify")),
        (1, 1, 2)
    );
    for hidden in [
        "control",
        "sampler",
        "writer",
        "Setting",
        "set_setting",
        "ask_db",
        "work",
    ] {
        // The module `control` is on the list, with the names from it.
        let field = t
            .windows(2)
            .any(|w| sign(w.first()) == "." && sign(w.get(1)) == hidden);
        assert!(!field, "{hidden}");
    }
    for (i, x) in t.iter().enumerate() {
        if sign(Some(x)) != "shared" {
            continue;
        }
        let (before, next) = (sign(t.get(i.wrapping_sub(1))), sign(t.get(i + 1)));
        let fine = match next {
            "." => OF_SHARED.contains(&sign(t.get(i + 2))),
            // `shared: Arc<Shared>`, and `View { shared }`.
            ":" => sign(t.get(i + 2)) == "Arc",
            "}" => before == "{",
            // `let shared = self.shared.clone()`
            "=" => before == "let",
            _ => false,
        };
        assert!(fine, "{before} shared {next} {}", sign(t.get(i + 2)));
        if next == "." && ["settings", "live", "rules", "activity"].contains(&sign(t.get(i + 2))) {
            // Read under a lock: `lock(&self.shared.settings).get(`, `lock(&..live).proc_now`.
            let then = (sign(t.get(i + 3)), sign(t.get(i + 4)), sign(t.get(i + 5)));
            assert!(
                then.0 == ")" && (then.1 == "." || then.1 == ";"),
                "{then:?}"
            );
            let reads = ["get", "apps", "proc_now", "procs", ""];
            assert!(then.1 == ";" || reads.contains(&then.2), "{then:?}");
            assert!(sign(t.get(i + 2)) != "settings" || then.2 == "get");
        }
    }
}

/// Whether each word in `text` that changes a table is one that `file` may use. SQL is the same in
/// small letters, so a sentence with such a word needs another word.
fn may_change(file: &str, text: &str) -> bool {
    let allowed = CHANGES.iter().find(|c| c.0 == file);
    let allowed = allowed.map_or(&[][..], |c| c.1);
    let words = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| SQL.contains(&w.to_ascii_uppercase().as_str()))
        .count();
    words == allowed.iter().filter(|a| text.starts_with(*a)).count()
}

#[test]
fn only_the_tables_of_the_ai_are_changed() {
    for (file, source, _) in FILES {
        for t in tokens(&without_tests(file, source)) {
            let Token::Text(text) = t else { continue };
            assert!(may_change(file, &text), "{file}: {text}");
        }
    }
    assert!(may_change("flags.rs", "INSERT INTO flag(client) VALUES(1)"));
    for bad in [
        "UPDATE ai_client SET state=2",
        "update ai_client set state=2",
        "Delete from rule",
        "INSERT INTO flag(client) VALUES(1); update rule set made=0",
    ] {
        assert!(!may_change("flags.rs", bad), "{bad}");
    }
}

/// The modules of `ai` in a list that no test here reads.
fn not_read(list: &str) -> Vec<String> {
    let of_ai = |name: &String| {
        let name = name.strip_prefix("crate::ai::")?;
        match name.split_once("::") {
            Some((module, _)) => Some(format!("{module}.rs")),
            // Of `mod.rs` only the types, which do nothing.
            None => name
                .starts_with(char::is_lowercase)
                .then(|| "mod.rs".into()),
        }
    };
    let mut all: Vec<_> = listed(list).iter().filter_map(of_ai).collect();
    all.retain(|m| !FILES.iter().any(|f| f.0 == m));
    all
}

/// Whoever moves a part of these files into a new one has to put that into `FILES`.
#[test]
fn every_file_of_the_ai_that_is_named_is_read() {
    for (file, _, list) in FILES {
        assert_eq!(not_read(list), [""; 0], "{file}");
    }
    assert_eq!(not_read("crate::ai::helper: go"), ["helper.rs"]);
    assert_eq!(not_read("crate::ai: About go"), ["mod.rs"]);
}

/// This test reads what it should.
#[test]
fn names_are_found() {
    let code = r##"
        // use crate::hidden;
        use crate::a::{self, B, c::{d, E}};
        use std::fs;
        fn f<'a>(x: &'a str) -> char {
            a::go(); d(); E::new(); g(crate::k::l::M::N, r#"crate::text"#, "\"crate::text");
            fs::remove_file("x"); other::thing(); u64::from(1); let b = '"'; '\''
        }
        extern "system" { fn Boom(x: u8); }
    "##;
    let found: Vec<_> = names(&tokens(code)).into_iter().collect();
    let want = [
        "crate::a::B",
        "crate::a::c::E",
        "crate::a::c::d",
        "crate::a::go",
        "crate::k::l::M",
        "extern::Boom",
        "other::thing",
        "std::fs::remove_file",
    ];
    assert_eq!(found, want);
    assert!(std::panic::catch_unwind(|| names(&tokens("use crate::a::*;"))).is_err());
    assert!(std::panic::catch_unwind(|| names(&tokens("use crate::a as b;"))).is_err());
}
