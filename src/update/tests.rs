use super::*;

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
