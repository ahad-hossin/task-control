use super::fetch::{child, exit_code, fetch, get, Child, Failure, Wanted};
use super::*;

use std::ffi::{c_void, OsString};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::mem::ManuallyDrop;
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::process::{Command, Stdio};
use std::ptr::null;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows::Win32::Networking::WinHttp::{
    WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
};
use windows::Win32::Security::Cryptography::{
    BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptSignHash,
};

use crate::single::{is_elevated, wide};

/// A key pair that lives as long as the test.
pub(super) struct Signer(BCRYPT_KEY_HANDLE);

impl Signer {
    pub fn new() -> Signer {
        let mut key = BCRYPT_KEY_HANDLE::default();
        // SAFETY: the handle outlives the calls and is destroyed once, by `drop`.
        unsafe {
            let made = BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut key, 256, 0);
            assert_eq!(made.0, 0);
            assert_eq!(BCryptFinalizeKeyPair(key, 0).0, 0);
        }
        Signer(key)
    }

    pub fn public(&self) -> Key {
        let (mut blob, mut len) = ([0; 72], 0);
        let to = Some(&mut blob[..]);
        // SAFETY: the buffer outlives the call.
        let done = unsafe { BCryptExportKey(self.0, None, BCRYPT_ECCPUBLIC_BLOB, to, &mut len, 0) };
        assert_eq!((done.0, len), (0, 72));
        blob[8..].try_into().unwrap()
    }

    /// `update.txt` with this signed part.
    pub fn sign(&self, text: &str) -> Vec<u8> {
        let (mut hash, mut signature, mut len) = ([0; 32], [0; 64], 0);
        // SAFETY: the buffers outlive the calls.
        unsafe {
            let done = BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, text.as_bytes(), &mut hash);
            assert_eq!(done.0, 0);
            let to = Some(&mut signature[..]);
            let done = BCryptSignHash(self.0, None, &hash, to, &mut len, BCRYPT_FLAGS(0));
            assert_eq!((done.0, len), (0, 64));
        }
        let hex: String = signature.iter().map(|b| format!("{b:02x}")).collect();
        format!("{hex}\n{text}").into_bytes()
    }
}

impl Drop for Signer {
    fn drop(&mut self) {
        // SAFETY: made by `new`, and not used any more.
        let _ = unsafe { BCryptDestroyKey(self.0) };
    }
}

pub(super) fn text() -> String {
    let hash = "0f".repeat(32);
    format!(
        "Task Control update 1\nversion 0.2.0\nsize 4711\nsha256 {hash}\nmin_schema 5\n\
         new Updates by themselves\nnew-de Aktualisierungen\nnew A second line\n"
    )
}

fn version(text: &str) -> Version {
    text.parse().unwrap()
}

#[test]
fn signed_news_are_read() {
    let signer = Signer::new();
    let news = verify(&signer.sign(&text()), &[signer.public()]).unwrap();
    let new = ["Updates by themselves", "A second line"];
    assert_eq!(
        news,
        News {
            version: version("0.2.0"),
            size: 4711,
            sha256: [0x0f; 32],
            min_schema: 5,
            new: new.map(String::from).to_vec(),
        }
    );
}

#[test]
fn only_our_keys_count() {
    let (main, spare, other) = (Signer::new(), Signer::new(), Signer::new());
    let keys = [main.public(), spare.public()];
    assert!(verify(&main.sign(&text()), &keys).is_some());
    assert!(verify(&spare.sign(&text()), &keys).is_some());
    assert_eq!(verify(&other.sign(&text()), &keys), None);
    assert_eq!(verify(&main.sign(&text()), &[]), None);
    // No point of the curve.
    assert_eq!(verify(&main.sign(&text()), &[[0; 64], [0xff; 64]]), None);
}

#[test]
fn a_changed_or_shortened_file_is_refused() {
    let signer = Signer::new();
    let (good, keys) = (signer.sign(&text()), [signer.public()]);
    for at in 0..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 1;
        assert_eq!(verify(&bad, &keys), None, "byte {at}");
        assert_eq!(verify(&good[..at], &keys), None, "first {at} bytes");
    }
    assert_eq!(verify(&[&good[..], b"\n"].concat(), &keys), None);
    assert_eq!(verify(&good.to_ascii_uppercase(), &keys), None);
}

#[test]
fn a_file_that_is_too_long_is_refused() {
    let signer = Signer::new();
    let keys = [signer.public()];
    let of = |len: usize| {
        let text = text() + "later ";
        let more = "x".repeat(len - 129 - text.len() - 1);
        signer.sign(&(text + &more + "\n"))
    };
    let most = MAX_NEWS as usize;
    assert_eq!(of(most).len(), most);
    assert!(verify(&of(most), &keys).is_some());
    assert_eq!(verify(&of(most + 1), &keys), None);
}

/// Signed by us, and still not what this version understands.
#[test]
fn known_keys_are_strict() {
    let good = text();
    assert!(parse(&good).is_some());
    for (from, to) in [
        ("update 1", "update 2"),
        ("version 0.2.0", "version 0.2"),
        ("version 0.2.0", "version 0.2.0.0"),
        ("version 0.2.0", "version 0.02.0"),
        ("version 0.2.0", "version +0.2.0"),
        ("version 0.2.0", "version  0.2.0"),
        ("version 0.2.0", "version 0.2.4294967296"),
        ("version 0.2.0", "version"),
        ("version 0.2.0\n", ""),
        ("version 0.2.0\n", "version 0.2.0\nversion 0.2.0\n"),
        ("size 4711", "size 0"),
        ("size 4711", "size -1"),
        ("size 4711", "size 33554433"),
        ("size 4711\n", ""),
        ("size 4711\n", "size 4711\nsize 4712\n"),
        ("sha256 0f", "sha256 0F"),
        ("sha256 0f", "sha256 "),
        ("sha256 0f", "sha256 0f0f"),
        ("sha256 0f", "SHA256 0f"),
        ("min_schema 5", "min_schema five"),
        ("min_schema 5\n", ""),
        ("min_schema 5\n", "min_schema 5\nmin_schema 5\n"),
        ("new A second line\n", "new A second line"),
        ("new A second line", "new"),
        ("new A second line", "new A\tline"),
        ("\n", "\r\n"),
    ] {
        let bad = good.replace(from, to);
        assert_ne!(bad, good);
        assert_eq!(parse(&bad), None, "{from:?} as {to:?}");
    }
    assert!(parse(&good.replace("size 4711", "size 33554432")).is_some());
}

#[test]
fn only_a_newer_version_is_offered() {
    let news = parse(&text()).unwrap();
    let offer = |ours, seen: Option<&str>, schema| {
        let seen = seen.map(version);
        news.offer(version(ours), seen, schema)
    };
    assert_eq!(offer("0.1.0", None, 6), Ok(()));
    assert_eq!(offer("0.1.10", Some("0.1.9"), 5), Ok(()));
    assert_eq!(offer("0.1.0", Some("0.2.0"), 6), Ok(()));
    for (ours, seen) in [
        ("0.2.0", None),
        ("0.2.1", None),
        ("0.10.0", None),
        ("1.0.0", None),
        ("0.1.0", Some("0.2.1")),
    ] {
        assert_eq!(offer(ours, seen, 6), Err(Refused::Old), "{ours} {seen:?}");
    }
    assert_eq!(offer("0.1.0", None, 4), Err(Refused::ByHand));
    // This program itself has a version that can be compared.
    assert!(version(env!("CARGO_PKG_VERSION")) < version("1000.0.0"));
}

/// A place for `UpdateSeen` that belongs to one test.
pub(super) struct Book(String);

impl Book {
    pub fn new(test: &str) -> Book {
        let id = std::process::id();
        let key = format!(r"Software\Task Control Test update {test} {id}");
        reg::create(Root::User, &key, true).unwrap();
        Book(key)
    }

    pub fn trust<'a>(&'a self, keys: &'a [Key]) -> Trust<'a> {
        Trust {
            keys,
            root: Root::User,
            book: &self.0,
        }
    }

    pub fn seen(&self) -> Option<String> {
        reg::text(Root::User, &self.0, SEEN).unwrap()
    }
}

impl Drop for Book {
    fn drop(&mut self) {
        let _ = reg::delete_key(Root::User, &self.0);
    }
}

#[test]
fn a_signed_version_counts_as_seen_whatever_comes_of_it() {
    let (signer, other, book) = (Signer::new(), Signer::new(), Book::new("seen"));
    let keys = [signer.public()];
    let trust = book.trust(&keys);
    let of = |version: &str, schema: &str| {
        let text = text().replace("0.2.0", version);
        text.replace("min_schema 5", &format!("min_schema {schema}"))
    };
    let judge = |version, schema| trust.judge(&signer.sign(&of(version, schema))).unwrap().1;
    // Not signed by us: nothing is noted.
    assert!(trust.judge(&other.sign(&of("900.0.0", "5"))).is_err());
    assert_eq!(book.seen(), None);
    // What we are is seen too.
    assert_eq!(judge("0.0.1", "5"), Err(Refused::Old));
    assert_eq!(book.seen().as_deref(), Some("0.0.1"));
    assert_eq!(judge("900.0.0", "5"), Ok(()));
    // By hand, and still nothing older is offered after it.
    assert_eq!(judge("900.10.0", "1000"), Err(Refused::ByHand));
    assert_eq!(book.seen().as_deref(), Some("900.10.0"));
    assert_eq!(judge("900.9.0", "5"), Err(Refused::Old));
    assert_eq!(judge("900.0.0", "5"), Err(Refused::Old));
    assert_eq!(book.seen().as_deref(), Some("900.10.0"));
    assert_eq!(judge("900.10.0", "5"), Ok(()));
    // Nowhere to note it.
    let nowhere = Trust {
        book: r"\",
        ..trust
    };
    assert!(nowhere.judge(&signer.sign(&of("901.0.0", "5"))).is_err());
}

#[test]
fn only_github_is_asked() {
    let good = |host: &str, path: &str| {
        Some(Address {
            secure: true,
            host: host.into(),
            port: 443,
            path: path.into(),
        })
    };
    let assets = "release-assets.githubusercontent.com";
    for (url, wanted) in [
        ("https://github.com/a/b", good("github.com", "/a/b")),
        ("https://github.com:443/", good("github.com", "/")),
        ("https://GitHub.com/A?b=/c", good("github.com", "/A?b=/c")),
        (
            "https://release-assets.githubusercontent.com/x%20y?sp=r&sig=a%2Bb%3D",
            good(assets, "/x%20y?sp=r&sig=a%2Bb%3D"),
        ),
    ] {
        assert_eq!(allowed(url), wanted, "{url}");
    }
    assert!(allowed(BASE).is_some());
    for url in [
        "http://github.com/a",
        "http://127.0.0.1:8080/a",
        "https://127.0.0.1/a",
        "ftp://github.com/a",
        "https://github.com:80/a",
        "https://github.com:0443/a",
        "https://github.com:/a",
        "https://me@github.com/a",
        "https://me:secret@github.com/a",
        "https://github.com:443@evil.com/a",
        "https://github.com.evil.com/a",
        "https://evilgithub.com/a",
        "https://www.github.com/a",
        "https://github.com./a",
        "https://evilgithubusercontent.com/a",
        "https://githubusercontent.com/a",
        "https://.githubusercontent.com/a",
        "https://a..githubusercontent.com/a",
        "https://a.githubusercontent.com.evil.com/a",
        "https://evil.com/github.com/a",
        "https://evil.com?.githubusercontent.com/a",
        "https://evil.com#.githubusercontent.com/a",
        "https://evil.com\\.githubusercontent.com/a",
        "https://evil.com%2f.githubusercontent.com/a",
        "https://github.com/a b",
        "https://github.com/a\\b",
        "https://github.com/a#b",
        "https://github.com/a\r\nHost: evil.com",
        "https://github.com/\u{e4}",
        "https://g\u{131}thub.com/a",
        "https://github.com",
        "https:///a",
        " https://github.com/a",
        // One without a host is put together by who follows it.
        "/a/b",
        "//github.com/a",
        "a/b",
        "",
    ] {
        assert_eq!(allowed(url), None, "{url:?}");
    }
}

#[test]
fn a_key_needs_a_real_place() {
    assert!(KEYS.is_empty() || !BASE.contains('<'));
}

// ---- the request

/// The rule of the tests: this PC, without HTTPS.
fn local(url: &str) -> Option<Address> {
    let address = split(url.strip_prefix("http://")?, false)?;
    (address.host == "127.0.0.1").then_some(address)
}

/// A server on this PC. It answers one connection after the other, each with one of `answers`, in
/// which `{base}` is its own address, and returns that address and what it was asked.
fn serve(answers: &[&str]) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://127.0.0.1:{}/",
        listener.local_addr().unwrap().port()
    );
    let answers: Vec<_> = answers.iter().map(|a| a.replace("{base}", &base)).collect();
    let run = move || {
        let answer = |answer: String| {
            let (mut stream, _) = listener.accept().unwrap();
            let asked = head(&mut stream);
            stream.write_all(answer.as_bytes()).unwrap();
            asked
        };
        answers.into_iter().map(answer).collect()
    };
    (base, std::thread::spawn(run))
}

/// Reads one request, which has no body.
fn head(stream: &mut TcpStream) -> String {
    let (mut head, mut byte) = (Vec::new(), [0]);
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

/// An answer with these lines in its head.
fn answer(status: &str, lines: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nConnection: close\r\n{lines}\r\n{body}")
}

fn found(location: &str) -> String {
    let lines = format!("Location: {location}\r\nSet-Cookie: a=b\r\nContent-Length: 0\r\n");
    answer("302 Found", &lines, "")
}

fn file(body: &str) -> String {
    let lines = format!("Content-Length: {}\r\n", body.len());
    answer("200 OK", &lines, body)
}

/// Asks such a server for `path`: the result, what was written, and what the server was asked.
fn asked(path: &str, max: u64, answers: &[&str]) -> (Result<(), Failure>, String, Vec<String>) {
    let (base, server) = serve(answers);
    let mut out = Vec::new();
    let result = get(&(base + path), local, max, &mut out);
    (
        result,
        String::from_utf8(out).unwrap(),
        server.join().unwrap(),
    )
}

#[test]
fn the_request_says_nothing_about_us() {
    let (result, out, asked) = asked("a%20b?c=%2B%3D&d=/", 5, &[&file("hello")]);
    assert_eq!((result, out.as_str()), (Ok(()), "hello"));
    let (first, host) = asked[0].split_once("Host: ").unwrap();
    assert_eq!(
        first,
        "GET /a%20b?c=%2B%3D&d=/ HTTP/1.1\r\nConnection: Keep-Alive\r\nUser-Agent: TaskControl\r\n"
    );
    assert!(host.starts_with("127.0.0.1:") && host.matches("\r\n").count() == 2);
}

#[test]
fn a_redirect_is_followed_without_cookies() {
    let answers = [
        found("{base}b?c=d%2F"),
        found("/c"),
        answer("301 Moved", "Location: {base}d\r\n", ""),
        answer("307 Moved", "Location: {base}e\r\n", ""),
        answer("308 Moved", "Location: {base}f\r\n", ""),
        file("here"),
    ];
    let (result, out, asked) = asked("a", 100, &answers.each_ref().map(String::as_str));
    assert_eq!((result, out.as_str()), (Ok(()), "here"));
    let lines: Vec<_> = asked.iter().map(|a| a.lines().next().unwrap()).collect();
    let paths = ["a", "b?c=d%2F", "c", "d", "e", "f"];
    assert_eq!(lines, paths.map(|p| format!("GET /{p} HTTP/1.1")));
    assert!(asked.iter().all(|a| !a.to_lowercase().contains("cookie")));
}

#[test]
fn redirects_come_to_an_end() {
    let again = found("{base}again");
    // The server answers six times; a seventh request would find nobody.
    let (result, out, asked) = asked("", 100, &[again.as_str(); 6]);
    assert_eq!((result, out.as_str()), (Err(Failure::BadAnswer), ""));
    assert_eq!(asked.len(), 6);
}

#[test]
fn another_place_is_not_asked() {
    for place in [
        "http://localhost:1/a",
        "https://127.0.0.1/a",
        "//127.0.0.1/a",
        "b",
        "",
    ] {
        let (result, out, _) = asked("a", 100, &[&found(place)]);
        assert_eq!(
            (result, out.as_str()),
            (Err(Failure::NewPlace), ""),
            "{place}"
        );
    }
    // Not even the first.
    let (mut out, listener) = (Vec::new(), TcpListener::bind("127.0.0.1:0").unwrap());
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let result = get(&url, allowed, 100, &mut out);
    assert_eq!(result, Err(Failure::NewPlace));
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

#[test]
fn anything_but_the_file_is_refused() {
    let login = "WWW-Authenticate: NTLM\r\nWWW-Authenticate: Negotiate\r\nContent-Length: 2\r\n";
    for bad in [
        answer("403 Forbidden", "Content-Length: 2\r\n", "no"),
        answer("410 Gone", "Content-Length: 2\r\n", "no"),
        answer("204 No Content", "", ""),
        answer("206 Partial Content", "Content-Length: 2\r\n", "no"),
        answer("500 Broken", "Content-Length: 2\r\n", "no"),
        answer("302 Found", "Content-Length: 0\r\n", ""),
        // Nobody signs in: one request, and no more.
        answer("401 Unauthorized", login, "no"),
        answer("407 Proxy", &login.replace("WWW", "Proxy"), "no"),
    ] {
        let (result, out, asked) = asked("a", 100, &[&bad]);
        assert_eq!(
            (result, out.as_str()),
            (Err(Failure::BadAnswer), ""),
            "{bad}"
        );
        assert!(!asked[0].contains("Authorization"));
    }
    // Only this one says that there is no such file.
    let missing = answer("404 Not Found", "Content-Length: 2\r\n", "no");
    let (result, out, _) = asked("a", 100, &[&missing]);
    assert_eq!((result, out.as_str()), (Err(Failure::NotFound), ""));
}

#[test]
fn a_file_that_is_too_long_ends() {
    // Told before, or only seen.
    let (result, out, _) = asked("a", 4, &[&file("12345")]);
    assert_eq!((result, out.as_str()), (Err(Failure::TooLong), ""));
    let (result, out, _) = asked("a", 4, &[&answer("200 OK", "", "12345")]);
    assert_eq!(result, Err(Failure::TooLong));
    assert!(out.len() <= 4);
    let (result, out, _) = asked("a", 5, &[&answer("200 OK", "", "12345")]);
    assert_eq!((result, out.as_str()), (Ok(()), "12345"));
}

#[test]
fn a_file_that_breaks_off_is_no_file() {
    let (result, _, _) = asked(
        "a",
        100,
        &[&answer("200 OK", "Content-Length: 9\r\n", "12345")],
    );
    assert_eq!(result, Err(Failure::NoConnection));
    let chunked = answer("200 OK", "Transfer-Encoding: chunked\r\n", "5\r\n12345\r\n");
    let (result, _, _) = asked("a", 100, &[&chunked]);
    assert_eq!(result, Err(Failure::NoConnection));
    let (result, _, _) = asked("a", 100, &[""]);
    assert_eq!(result, Err(Failure::NoConnection));
}

#[test]
fn a_silent_server_is_given_up() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let begun = Instant::now();
    let result = get(&url, local, 100, &mut Vec::new());
    assert_eq!(result, Err(Failure::NoConnection));
    assert!(begun.elapsed() < Duration::from_secs(20));
    // Nobody there at all.
    drop(listener);
    assert_eq!(
        get(&url, local, 100, &mut Vec::new()),
        Err(Failure::NoConnection)
    );
}

/// A server without a certificate: the first byte it gets says whether we want one.
#[test]
fn https_is_really_used() {
    let rule: Rule = |url| {
        let address = split(url.strip_prefix("https://")?, true)?;
        (address.host == "127.0.0.1").then_some(address)
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/a", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut first = [0];
        stream.read_exact(&mut first).unwrap();
        // For who asks without it, this would be the file.
        let _ = stream.write_all(file("hello").as_bytes());
        first[0]
    });
    let mut out = Vec::new();
    let result = get(&url, rule, 100, &mut out);
    assert_eq!((result, out.len()), (Err(Failure::NoConnection), 0));
    assert_eq!(server.join().unwrap(), 22, "no TLS handshake");
}

// ---- the child

/// Not a test of its own: the process that asks, for the tests below. It does what `job:` says and
/// ends with an exit code.
#[test]
#[ignore = "started by other tests"]
fn fetching_child() {
    let Some(job) = std::env::args().find_map(|a| a.strip_prefix("job:").map(String::from)) else {
        return;
    };
    let mut out = std::io::stderr();
    let (kind, what) = job.split_once('|').unwrap();
    let code = match kind {
        "get" => exit_code(get(what, local, MAX_PROGRAM, &mut out)),
        "invalid" => {
            let anywhere: Rule = |url| split(url.strip_prefix("https://")?, true);
            exit_code(get(
                "https://taskcontrol.invalid/a",
                anywhere,
                100,
                &mut out,
            ))
        }
        "hold" => {
            let _open = TcpStream::connect(what).unwrap();
            std::thread::sleep(Duration::from_secs(60));
            0
        }
        "parent" => {
            let _child = run(&format!("hold|{what}"));
            std::thread::sleep(Duration::from_secs(60));
            0
        }
        "endless" => {
            while out.write_all(&[7; 4096]).is_ok() {}
            0
        }
        "drip" => {
            while out.write_all(&[7]).is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
            0
        }
        "rights" => {
            let handle = what.parse::<usize>().unwrap() as *mut c_void;
            // SAFETY: a number that is no handle of a file fails, and nothing is closed.
            let file = ManuallyDrop::new(unsafe { File::from_raw_handle(handle) });
            let exe = std::env::current_exe().unwrap().metadata().unwrap().len();
            let given = file.metadata().is_ok_and(|file| file.len() == exe);
            write!(out, "admin {}, given {given}", is_elevated()).unwrap();
            0
        }
        "proxy" => {
            out.write_all(proxy_settings().as_bytes()).unwrap();
            0
        }
        "code" => what.parse().unwrap(),
        _ => unreachable!(),
    };
    std::process::exit(code);
}

fn job(job: &str) -> [String; 4] {
    let test = "update::tests::fetching_child";
    ["--exact", test, "--ignored", &format!("job:{job}")].map(String::from)
}

fn run(what: &str) -> Child {
    Child::start(&job(what)).unwrap()
}

/// The result of a child that has up to 30 seconds, and what it sent.
fn received(what: &str, max: u64) -> (Result<(), Failure>, Vec<u8>) {
    let mut out = Vec::new();
    let result = run(what).receive(max, Duration::from_secs(30), &mut out);
    (result, out)
}

#[test]
fn a_child_brings_the_file() {
    let body = "0123456789abcdef".repeat(200_000);
    let (base, server) = serve(&[&found("{base}b"), &file(&body)]);
    let (result, out) = received(&format!("get|{base}a"), MAX_PROGRAM);
    assert_eq!(result, Ok(()));
    assert!(out == body.as_bytes(), "{} bytes", out.len());
    server.join().unwrap();
}

#[test]
fn a_child_says_why_it_failed() {
    let (base, server) = serve(&[&answer("404 Not Found", "", "no")]);
    let (result, out) = received(&format!("get|{base}a"), 100);
    assert_eq!((result, out.len()), (Err(Failure::NotFound), 0));
    server.join().unwrap();
    use Failure::*;
    for (code, wanted) in [
        ("0", Ok(())),
        ("1", Err(Broken)),
        ("10", Err(NoConnection)),
        ("11", Err(NewPlace)),
        ("15", Err(Off)),
        ("259", Err(Broken)), // "still running", if it is asked that way
        ("-1", Err(Broken)),
    ] {
        assert_eq!(
            received(&format!("code|{code}"), 100),
            (wanted, vec![]),
            "{code}"
        );
    }
}

#[test]
fn a_bad_child_is_ended() {
    let (result, out) = received("endless|", 100_000);
    assert_eq!(result, Err(Failure::TooLong));
    assert!(out.len() <= 100_000 && out.iter().all(|&b| b == 7));
    // One that says nothing, and one that never comes to an end.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let hold = format!("hold|{}", listener.local_addr().unwrap());
    for what in [hold.as_str(), "drip|"] {
        let begun = Instant::now();
        let result = run(what).receive(100_000, Duration::from_secs(1), &mut Vec::new());
        assert_eq!(result, Err(Failure::NoConnection), "{what}");
        assert!(begun.elapsed() < Duration::from_secs(20), "{what}");
    }
    // Nowhere to put it.
    let result = run("drip|").receive(100, Duration::from_secs(30), &mut &mut [0u8; 0][..]);
    assert_eq!(result, Err(Failure::NotWritten));
}

/// Not only when something comes: a silent child is ended too.
#[test]
fn who_gets_the_file_can_end_it() {
    struct Until(Instant);
    impl Write for Until {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            unreachable!()
        }
        fn flush(&mut self) -> std::io::Result<()> {
            match self.0 > Instant::now() {
                true => Ok(()),
                false => Err(ErrorKind::Interrupted.into()),
            }
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let child = run(&format!("hold|{}", listener.local_addr().unwrap()));
    let begun = Instant::now();
    let mut out = Until(begun + Duration::from_millis(500));
    let result = child.receive(100, Duration::from_secs(60), &mut out);
    assert_eq!(result, Err(Failure::NotWritten));
    assert!(begun.elapsed() < Duration::from_secs(20));
}

/// Waits for a child that connects and then only waits, and lets `end` do its work: the connection
/// has to break, which only the end of the child does.
fn ends(listener: &TcpListener, end: impl FnOnce()) {
    let (mut stream, _) = listener.accept().unwrap();
    let short = Some(Duration::from_millis(300));
    stream.set_read_timeout(short).unwrap();
    let kind = |r: std::io::Result<usize>| r.map_err(|e| e.kind());
    let waits = kind(stream.read(&mut [0]));
    assert_eq!(waits, Err(ErrorKind::TimedOut));
    end();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let ended = kind(stream.read(&mut [0]));
    assert!(
        matches!(ended, Ok(0) | Err(ErrorKind::ConnectionReset)),
        "{ended:?}"
    );
}

#[test]
fn a_child_ends_with_its_parent() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let place = listener.local_addr().unwrap();
    let child = run(&format!("hold|{place}"));
    ends(&listener, || drop(child));
    // Also when the parent is ended from outside.
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .args(job(&format!("parent|{place}")))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    ends(&listener, || parent.kill().unwrap());
    parent.wait().unwrap();
}

#[test]
fn a_child_gets_one_handle_and_no_rights() {
    let file = File::open(std::env::current_exe().unwrap()).unwrap();
    let handle = file.as_raw_handle();
    // SAFETY: the handle is open.
    unsafe { SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }
        .unwrap();
    let (result, out) = received(&format!("rights|{}", handle as usize), 100);
    let out = String::from_utf8(out).unwrap();
    assert_eq!((result, out.as_str()), (Ok(()), "admin false, given false"));
}

#[test]
fn a_child_is_told_no_address() {
    let read = |args: &[&str]| Wanted::read(args.iter().map(Into::into));
    let program = Wanted::Program(version("0.2.0"));
    assert_eq!(read(&["news"]), Some(Wanted::News));
    assert_eq!(read(&["program", "0.2.0"]), Some(program));
    for wanted in [Wanted::News, program] {
        let args = wanted.args();
        assert_eq!(args[0], "--fetch");
        assert_eq!(Wanted::read(args[1..].iter().map(Into::into)), Some(wanted));
        assert!(allowed(&wanted.url(BASE)).is_some());
    }
    let base = "https://github.com/a/b/releases/";
    let urls = [Wanted::News, program].map(|wanted| wanted.url(base));
    assert_eq!(
        urls,
        [
            "latest/download/update.txt",
            "download/v0.2.0/taskcontrol.exe"
        ]
        .map(|p| base.to_string() + p)
    );
    for args in [
        &[][..],
        &["News"],
        &["news", ""],
        &["news", "https://github.com/"],
        &["https://github.com/a"],
        &["program"],
        &["program", "0.2"],
        &["program", "v0.2.0"],
        &["program", "../0.2.0"],
        &["program", "0.2.0", "0.3.0"],
    ] {
        assert_eq!(read(args), None, "{args:?}");
    }
}

#[test]
fn without_a_key_nothing_is_asked() {
    if KEYS.is_empty() {
        let mut out = Vec::new();
        assert_eq!(fetch(Wanted::News, MAX_NEWS, &mut out), Err(Failure::Off));
        let args = ["news"].map(OsString::from);
        assert_eq!(child(args.into_iter()), Failure::Off as i32);
        assert!(out.is_empty());
    }
}

// ---- the proxy

/// What the user has set, as WinHTTP reads it.
fn proxy_settings() -> String {
    let mut c = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // SAFETY: the record outlives the call. Its texts are left to the end of the process.
    let done = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut c) };
    // SAFETY: Windows gives texts that end in NUL, or none.
    let text = |p: PWSTR| (!p.is_null()).then(|| unsafe { p.to_string() });
    let texts = [c.lpszAutoConfigUrl, c.lpszProxy, c.lpszProxyBypass].map(text);
    format!(
        "{:?} {} {texts:?}",
        done.map_err(|e| e.code()),
        c.fAutoDetect.as_bool()
    )
}

#[test]
fn a_child_sees_our_proxy_settings() {
    let (result, out) = received("proxy|", 10_000);
    assert_eq!(result, Ok(()));
    assert_eq!(String::from_utf8(out).unwrap(), proxy_settings());
}

/// `INTERNET_PER_CONN_OPTIONW`
#[repr(C)]
struct ProxyOption(u32, usize);

/// `INTERNET_PER_CONN_OPTION_LISTW`
#[repr(C)]
struct ProxyOptions {
    size: u32,
    connection: *const u16,
    count: u32,
    error: u32,
    options: *mut ProxyOption,
}

/// Changes the proxy of this user, or takes it away.
fn set_proxy(proxy: Option<&str>) {
    windows_core::link!("wininet.dll" "system" fn InternetSetOptionW(internet: *const c_void,
        option: u32, buffer: *const c_void, len: u32) -> i32);
    let server = wide(proxy.unwrap_or_default());
    let flags = if proxy.is_some() { 1 | 2 } else { 1 }; // PROXY_TYPE_DIRECT, PROXY_TYPE_PROXY
    let mut options = [
        ProxyOption(1, flags),                    // INTERNET_PER_CONN_FLAGS
        ProxyOption(2, server.as_ptr() as usize), // INTERNET_PER_CONN_PROXY_SERVER
    ];
    let list = ProxyOptions {
        size: size_of::<ProxyOptions>() as u32,
        connection: null(),
        count: 2,
        error: 0,
        options: options.as_mut_ptr(),
    };
    // SAFETY: the record and what it points to outlive the calls. 75 sets it, 39 and 37 tell the
    // programs that run.
    unsafe {
        let done = InternetSetOptionW(null(), 75, (&raw const list).cast(), list.size);
        assert_ne!(done, 0, "{}", windows::core::Error::from_thread());
        InternetSetOptionW(null(), 39, null(), 0);
        InternetSetOptionW(null(), 37, null(), 0);
    }
}

/// The proxy of the user is asked, although we have administrator rights and the child has not. It
/// wants a password and gets none.
#[test]
#[ignore = "needs admin and changes the proxy, so only on GitHub's PC"]
fn admin_a_child_uses_the_proxy_of_the_user() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        println!("not on GitHub's PC: nothing done");
        return;
    }
    assert!(is_elevated());
    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            set_proxy(None);
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _back = Back;
    set_proxy(Some(&listener.local_addr().unwrap().to_string()));
    let (tx, asked) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = tx.send(head(&mut stream));
            let login = "Proxy-Authenticate: NTLM\r\nProxy-Authenticate: Negotiate\r\n\
                         Content-Length: 0\r\n";
            let answer = answer("407 Proxy Authentication Required", login, "");
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    // Windows may take a moment to pass the change on.
    for _ in 0..10 {
        let (result, out) = received("invalid|", 100);
        println!("{result:?}, settings {}", proxy_settings());
        assert!(result.is_err() && out.is_empty());
        let heads: Vec<String> = asked.try_iter().collect();
        if !heads.is_empty() {
            assert_eq!(result, Err(Failure::BadAnswer));
            assert!(
                heads[0].starts_with("CONNECT taskcontrol.invalid:443 "),
                "{heads:?}"
            );
            let secret = |head: &String| head.to_lowercase().contains("authorization");
            assert!(!heads.iter().any(secret), "{heads:?}");
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    panic!("the child did not ask the proxy");
}

/// For `tools/release.ps1`: would installed copies take the release in the folder `TC_RELEASE`?
/// `TC_RELEASE_KEY`: the key they have, if this build no longer carries it.
#[test]
#[ignore = "started by tools/release.ps1"]
fn release_folder() {
    let folder = std::env::var_os("TC_RELEASE").expect("TC_RELEASE names the folder");
    let folder = std::path::PathBuf::from(folder);
    let other = std::env::var("TC_RELEASE_KEY").ok();
    let other = other.map(|hex| bytes::<64>(hex.as_bytes()).expect("TC_RELEASE_KEY"));
    let keys = other.as_ref().map_or(KEYS, std::slice::from_ref);
    let text = std::fs::read(folder.join("update.txt")).unwrap();
    let news =
        verify(&text, keys).expect("update.txt is not signed by a trusted key, or unreadable");
    assert_eq!(news.version, Version::ours());
    assert!(news.min_schema <= db::VERSION);
    let mut exe = File::open(folder.join("taskcontrol.exe")).unwrap();
    assert_eq!(exe.metadata().unwrap().len(), news.size);
    assert_eq!(crate::facts::sha256(&mut exe), Some(news.sha256));
}
