//! Asks GitHub, by WinHTTP. What comes back is not to be believed before `update::verify`.
//!
//! WinHTTP finds the proxy of the user and checks the certificate as Windows always does. It gets
//! no cookies and never signs in, neither to a server nor to a proxy: a false one would get the
//! hash of the password.

use std::ffi::c_void;
use std::io::Write;
use std::ptr::{null, null_mut};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE,
};

use super::{Address, Rule};

/// How often GitHub may send us on.
const REDIRECTS: usize = 5;
/// How long the other side may be silent, in milliseconds.
const PATIENCE: i32 = if cfg!(test) { 3_000 } else { 30_000 };

/// Why there is no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Also when it broke off on the way.
    NoConnection,
    /// Sent on to a place that is not GitHub: "Get this version by hand."
    NewPlace,
    /// Something else than the file, for example 404.
    BadAnswer,
    TooLong,
    /// What came could not be passed on.
    NotWritten,
}

impl From<windows::core::Error> for Failure {
    fn from(_: windows::core::Error) -> Failure {
        Failure::NoConnection
    }
}

/// A handle of WinHTTP.
struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Handle, Failure> {
        if handle.is_null() {
            return Err(Failure::NoConnection);
        }
        Ok(Handle(handle))
    }

    fn set(&self, option: u32, value: u32) -> windows::core::Result<()> {
        // SAFETY: the handle is open, and each of our options is one number.
        unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_le_bytes())) }
    }

    /// A line of the answer's head.
    fn header(&self, what: u32) -> Option<String> {
        let mut text = vec![0u16; 8192];
        let mut len = size_of_val(&text[..]) as u32;
        let to = Some(text.as_mut_ptr().cast());
        // SAFETY: `len` is the size of `text` in bytes. Windows makes it that of the answer.
        unsafe { WinHttpQueryHeaders(self.0, what, PCWSTR::null(), to, &mut len, null_mut()) }
            .ok()?;
        String::from_utf16(&text[..len as usize / 2]).ok()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Writes the file at `url` to `out`, at most `max` bytes. `rule` also decides about every place we
/// are sent on to. After a failure, part of it may have been written.
pub fn get(url: &str, rule: Rule, max: u64, out: &mut dyn Write) -> Result<(), Failure> {
    let mut address = rule(url).ok_or(Failure::NewPlace)?;
    let (name, proxy) = (w!("TaskControl"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY);
    // SAFETY: plain calls; the handle is closed by `Handle`.
    let session = unsafe {
        let session = Handle::new(WinHttpOpen(name, proxy, None, None, 0))?;
        WinHttpSetTimeouts(session.0, PATIENCE, PATIENCE, PATIENCE, PATIENCE)?;
        session
    };
    let tls_1_2 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
    // Windows 10 does not know TLS 1.3 here.
    session
        .set(
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            tls_1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        )
        .or_else(|_| session.set(WINHTTP_OPTION_SECURE_PROTOCOLS, tls_1_2))?;
    for _ in 0..=REDIRECTS {
        let Some(location) = ask(&session, &address, max, out)? else {
            return Ok(());
        };
        address = follow(&address, &location, rule).ok_or(Failure::NewPlace)?;
    }
    Err(Failure::BadAnswer)
}

/// One request. Returns where it sends us on to, or `None` when the file is written.
fn ask(
    session: &Handle,
    address: &Address,
    max: u64,
    out: &mut dyn Write,
) -> Result<Option<String>, Failure> {
    let (host, path) = (HSTRING::from(&address.host), HSTRING::from(&address.path));
    let flags = if address.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: the texts outlive the calls; the handles are closed by `Handle`, the request first.
    let (_connection, request) = unsafe {
        let connection = Handle::new(WinHttpConnect(session.0, &host, address.port, 0))?;
        let request = WinHttpOpenRequest(connection.0, w!("GET"), &path, None, None, null(), flags);
        (connection, Handle::new(request)?)
    };
    request.set(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION,
    )?;
    request.set(
        WINHTTP_OPTION_AUTOLOGON_POLICY,
        WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    // SAFETY: the request is open; nothing is sent but its head.
    unsafe {
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, null_mut())?;
    }
    match request.header(WINHTTP_QUERY_STATUS_CODE).as_deref() {
        Some("200") => {}
        Some("301" | "302" | "303" | "307" | "308") => {
            let location = request.header(WINHTTP_QUERY_LOCATION);
            return location.map(Some).ok_or(Failure::BadAnswer);
        }
        _ => return Err(Failure::BadAnswer),
    }
    let length = request.header(WINHTTP_QUERY_CONTENT_LENGTH);
    let length = length.and_then(|length| length.parse::<u64>().ok());
    if length.is_some_and(|length| length > max) {
        return Err(Failure::TooLong);
    }
    let (mut buf, mut read) = (vec![0u8; 64 * 1024], 0);
    loop {
        let mut n = 0;
        let to = buf.as_mut_ptr().cast();
        // SAFETY: the length is that of `buf`.
        unsafe { WinHttpReadData(request.0, to, buf.len() as u32, &mut n)? };
        if n == 0 {
            break;
        }
        read += u64::from(n);
        if read > max {
            return Err(Failure::TooLong);
        }
        let done = out.write_all(&buf[..n as usize]);
        done.map_err(|_| Failure::NotWritten)?;
    }
    if length.is_some_and(|length| length != read) {
        return Err(Failure::NoConnection);
    }
    Ok(None)
}

/// Where a redirect leads. GitHub names the whole address; the same host without its name is also
/// understood, since a copy that is installed cannot learn it later.
fn follow(from: &Address, location: &str, rule: Rule) -> Option<Address> {
    if location.starts_with('/') && !location.starts_with("//") {
        let (kind, host, port) = (
            ["http", "https"][from.secure as usize],
            &from.host,
            from.port,
        );
        return rule(&format!("{kind}://{host}:{port}{location}"));
    }
    rule(location)
}
