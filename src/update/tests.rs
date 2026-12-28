use super::fetch::{get, Failure};
use super::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Security::Cryptography::{
    BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptSignHash,
};

/// A key pair that lives as long as the test.
struct Signer(BCRYPT_KEY_HANDLE);

impl Signer {
    fn new() -> Signer {
        let mut key = BCRYPT_KEY_HANDLE::default();
        // SAFETY: the handle outlives the calls and is destroyed once, by `drop`.
        unsafe {
            let made = BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut key, 256, 0);
            assert_eq!(made.0, 0);
            assert_eq!(BCryptFinalizeKeyPair(key, 0).0, 0);
        }
        Signer(key)
    }

    fn public(&self) -> Key {
        let (mut blob, mut len) = ([0; 72], 0);
        let to = Some(&mut blob[..]);
        // SAFETY: the buffer outlives the call.
        let done = unsafe { BCryptExportKey(self.0, None, BCRYPT_ECCPUBLIC_BLOB, to, &mut len, 0) };
        assert_eq!((done.0, len), (0, 72));
        blob[8..].try_into().unwrap()
    }

    /// `update.txt` with this signed part.
    fn sign(&self, text: &str) -> Vec<u8> {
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

fn text() -> String {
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
        answer("404 Not Found", "Content-Length: 2\r\n", "no"),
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
