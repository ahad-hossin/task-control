//! Opens files that somebody else has named, without waiting for that somebody and without going to
//! a computer of their choice.
//!
//! We are elevated, and the file can belong to a program that wishes us ill. It can hold an oplock
//! on the file, for which an ordinary open waits for ever. And a link can lead to a network path,
//! where Windows would sign in with our name before anything is read.

use std::ffi::c_void;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{HANDLE, NTSTATUS, UNICODE_STRING};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

windows::core::link!("ntdll.dll" "system" fn NtCreateFile(handle: *mut HANDLE, access: u32,
    attributes: *const Attributes, io: *mut IO_STATUS_BLOCK, size: *const i64, flags: u32,
    share: u32, how: u32, options: u32, ea: *const c_void, ea_len: u32) -> NTSTATUS);

/// `OBJECT_ATTRIBUTES`, whose feature is not enabled.
#[repr(C)]
struct Attributes {
    length: u32,
    root: HANDLE,
    name: *const UNICODE_STRING,
    attributes: u32,
    security: *const c_void,
    quality: *const c_void,
}

/// To wait on it and read its attributes. Neither meets an oplock or the sharing of others.
const LOOK: u32 = 0x10_0080;
/// `LOOK`, and to read a file or list a folder.
const READ: u32 = 0x10_0081;
/// `OBJ_CASE_INSENSITIVE`, and `OBJ_DONT_REPARSE`: an error in place of following a link.
const ANY_CASE: u32 = 0x40;
const NO_LINKS: u32 = 0x1000;
/// Synchronous, complete if oplocked.
const OPTIONS: u32 = 0x20 | 0x100;
/// Open the link itself; and what it has to be.
const LINK: u32 = 0x20_0000;
const FOLDER: u32 = 1;
const NO_FOLDER: u32 = 0x40;

const PATH_NOT_FOUND: u32 = 0xC000_003A;
/// What Windows says of a file that is not there: no such name, not a possible name, no such
/// folder, a wrong path, a name that is too long, and a file where a folder should be.
const NOT_THERE: [u32; 6] = [
    0xC000_0034,
    0xC000_0033,
    PATH_NOT_FOUND,
    0xC000_003B,
    0xC000_0106,
    0xC000_0103,
];
const LINK_ON_THE_WAY: u32 = 0xC000_050B;
/// `IO_REPARSE_TAG_MOUNT_POINT` and `IO_REPARSE_TAG_SYMLINK`.
const JUNCTION: u32 = 0xA000_0003;
const SYMLINK: u32 = 0xA000_000C;
const DRIVE_REMOTE: u32 = 4;
/// Links followed one after the other. Two can lead to each other.
const MOST_LINKS: usize = 16;

/// `share` as in `CreateFileW`. Fails where `File::open` would wait. Once this is open nobody can
/// take an oplock that makes a later open wait. A link is opened itself, but those above it are
/// followed, wherever they lead.
pub(crate) fn open_sharing(path: &Path, folder: bool, share: u32) -> Result<File> {
    let full: Vec<u16> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .collect();
    let text = |s: &str| s.encode_utf16().collect::<Vec<_>>();
    let rest = |start: &str| full.strip_prefix(text(start).as_slice());
    let name = match (rest(r"\\?\"), rest(r"\\")) {
        (Some(rest), _) => [text(r"\??\"), rest.to_vec()].concat(),
        (None, Some(share)) => [text(r"\??\UNC\"), share.to_vec()].concat(),
        (None, None) => [text(r"\??\"), full.clone()].concat(),
    };
    let kind = LINK | if folder { FOLDER } else { NO_FOLDER };
    nt_open(None, name, ANY_CASE, READ, share, kind).map_err(|_| ErrorKind::Other.into())
}

fn nt_open(
    root: Option<&File>,
    mut name: Vec<u16>,
    attributes: u32,
    access: u32,
    share: u32,
    kind: u32,
) -> std::result::Result<File, u32> {
    let length = u16::try_from(name.len() * 2).map_err(|_| PATH_NOT_FOUND)?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: PWSTR(name.as_mut_ptr()),
    };
    let attributes = Attributes {
        length: size_of::<Attributes>() as u32,
        root: root.map_or(HANDLE::default(), |r| HANDLE(r.as_raw_handle())),
        name: &name,
        attributes,
        security: std::ptr::null(),
        quality: std::ptr::null(),
    };
    let mut handle = HANDLE::default();
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: the name, its text and the attributes live until the call returns.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attributes,
            &mut io,
            std::ptr::null(),
            0,
            share,
            1, // only what is there
            OPTIONS | kind,
            std::ptr::null(),
            0,
        )
    };
    // SAFETY: opened just now where the status is no error.
    let file = (status.0 >= 0).then(|| unsafe { File::from_raw_handle(handle.0) });
    // Above 0: it is oplocked, and reading would wait.
    file.filter(|_| status.0 == 0).ok_or(status.0 as u32)
}

/// Opens a file on a drive of this PC and gives its path without links. Links are followed only to
/// other places on this PC: Windows gets no path here on which it could follow one itself.
///
/// `NotFound`: there is no such file. `Unsupported`: it is on the network or a link leads there.
/// Anything else may pass, such as a file that another program keeps to itself.
pub(crate) fn local(path: &str, share: u32) -> Result<(File, String)> {
    walk(path, READ, share, NO_FOLDER)
}

/// The same only to look at size, times and attributes, for which nobody has to give way. Also of a
/// folder.
pub(crate) fn look(path: &str) -> Result<std::fs::Metadata> {
    walk(path, LOOK, 7, 0)?.0.metadata()
}

fn walk(path: &str, access: u32, share: u32, kind: u32) -> Result<(File, String)> {
    // `.`, `..` and `/` are taken out here: below, Windows does not do that.
    let full = matches!(path.as_bytes(), [c, b':', b'\\', ..] if c.is_ascii_alphabetic());
    let mut path = match full {
        true => whole(path)?,
        false => path.to_string(),
    };
    for _ in 0..MOST_LINKS {
        let (root, rest) = split(&path)?;
        let name = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let drive = nt_open(
            None,
            name(&format!(r"\??\{root}")),
            ANY_CASE,
            LOOK,
            7,
            FOLDER,
        );
        let drive = drive.map_err(error)?;
        let open = |rest: &str, access, share, kind| {
            nt_open(
                Some(&drive),
                name(rest),
                ANY_CASE | NO_LINKS,
                access,
                share,
                kind,
            )
        };
        match open(rest, access, share, kind) {
            Err(LINK_ON_THE_WAY) => {}
            Err(e) => return Err(error(e)),
            Ok(file) => return Ok((file, path)),
        }
        // The first part of the path that is a link.
        let ends = rest.match_indices('\\').map(|(i, _)| i);
        let find = |end| {
            let link = open(&rest[..end], LOOK, 7, LINK).map_err(error);
            let to = link.and_then(|link| target(&link));
            to.map(|to| Some((end, to?))).transpose()
        };
        let mut found = ends.chain([rest.len()]).filter_map(find);
        let (end, to) = found.next().ok_or(ErrorKind::Other)??;
        let start = path.len() - rest.len();
        let after = &path[start + end..];
        path = match to {
            Target::Full(to) => format!("{}{after}", to.trim_end_matches('\\')),
            Target::Beside(to) => {
                let folder = rest[..end].rfind('\\').map_or(start, |i| start + i + 1);
                let joined = format!("{}{to}{after}", &path[..folder]);
                whole(&joined)?
            }
        };
    }
    Err(ErrorKind::Unsupported.into())
}

/// Of a full path.
fn whole(path: &str) -> Result<String> {
    let path = std::path::absolute(path)?.into_os_string();
    path.into_string()
        .map_err(|_| ErrorKind::Unsupported.into())
}

fn error(status: u32) -> Error {
    match NOT_THERE.contains(&status) {
        true => ErrorKind::NotFound.into(),
        false => ErrorKind::Other.into(),
    }
}

/// `X:\` and `Volume{...}\`, where a drive without a letter is, and what follows. Nothing on the
/// network, also not behind a letter.
fn split(path: &str) -> Result<(&str, &str)> {
    let no = || Error::from(ErrorKind::Unsupported);
    let plain = path.strip_prefix(r"\\?\").unwrap_or(path);
    let at = plain.find('\\').ok_or_else(no)? + 1;
    let (root, rest) = plain.split_at(at);
    let letter = matches!(root.as_bytes(), [c, b':', b'\\'] if c.is_ascii_alphabetic());
    let volume = root.starts_with("Volume{") && root.ends_with(r"}\");
    if rest.is_empty() || !(letter || volume) {
        return Err(no());
    }
    // SAFETY: the text lives through the call.
    if letter && unsafe { GetDriveTypeW(&HSTRING::from(root)) } == DRIVE_REMOTE {
        return Err(no());
    }
    if rest.contains('/') || rest.split('\\').any(|p| matches!(p, "." | "..")) {
        return Err(no());
    }
    Ok((root, rest))
}

#[derive(Debug, PartialEq)]
enum Target {
    /// `X:\...` or `\\?\Volume{...}\...`
    Full(String),
    /// From the folder of the link.
    Beside(String),
}

/// Where an open link leads. `None`: it is none. A link of another kind is no file of ours to read.
fn target(link: &File) -> Result<Option<Target>> {
    use std::os::windows::fs::MetadataExt;
    if link.metadata()?.file_attributes() & 0x400 == 0 {
        return Ok(None); // FILE_ATTRIBUTE_REPARSE_POINT
    }
    // MAXIMUM_REPARSE_DATA_BUFFER_SIZE
    let (mut buf, mut n) = (vec![0u8; 16 * 1024], 0);
    // SAFETY: the handle is open and the length is that of `buf`.
    let got = unsafe {
        let (h, out) = (HANDLE(link.as_raw_handle()), Some(buf.as_mut_ptr().cast()));
        let len = buf.len() as u32;
        DeviceIoControl(
            h,
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            out,
            len,
            Some(&mut n),
            None,
        )
    };
    got.map_err(|_| Error::from(ErrorKind::Other))?;
    buf.truncate(n as usize);
    lead(&buf)
}

/// From a `REPARSE_DATA_BUFFER`.
fn lead(buf: &[u8]) -> Result<Option<Target>> {
    let no = || Error::from(ErrorKind::Unsupported);
    let short = |at: usize| {
        let b = buf.get(at..at + 2)?;
        Some(u16::from_le_bytes([b[0], b[1]]))
    };
    let tag = buf.first_chunk().map(|b| u32::from_le_bytes(*b));
    let (names, beside) = match tag {
        Some(JUNCTION) => (16, false),
        Some(SYMLINK) => (20, short(16).ok_or_else(no)? & 1 == 1),
        // Placed by a filter of Windows, such as a compressed file or one of OneDrive: no link.
        Some(tag) if tag & 0x2000_0000 == 0 => return Ok(None),
        _ => return Err(no()),
    };
    let (at, len) = short(8).zip(short(10)).ok_or_else(no)?;
    let from = names + usize::from(at);
    let text = buf.get(from..from + usize::from(len)).ok_or_else(no)?;
    let text: Vec<u16> = text
        .as_chunks()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect();
    let text = String::from_utf16(&text).map_err(|_| no())?;
    if beside {
        // `\folder` is from the root of the drive, which nobody makes.
        return if text.starts_with(['\\', '/']) || text.contains(':') {
            Err(no())
        } else {
            Ok(Some(Target::Beside(text)))
        };
    }
    let full = text.strip_prefix(r"\??\").ok_or_else(no)?;
    Ok(Some(Target::Full(match full.starts_with("Volume{") {
        true => format!(r"\\?\{full}"),
        false => full.to_string(), // `UNC\server\share` is no drive, which `split` finds
    })))
}

#[cfg(test)]
pub(crate) mod tests;
