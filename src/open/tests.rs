use std::os::windows::fs::{symlink_dir, symlink_file};
use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::core::{Owned, PCWSTR};
use windows::Win32::Foundation::{ERROR_IO_PENDING, GENERIC_READ};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::FSCTL_REQUEST_BATCH_OPLOCK;
use windows::Win32::System::Threading::{CreateEventW, CREATE_NO_WINDOW};
use windows::Win32::System::IO::OVERLAPPED;

use super::*;
use crate::recorder::test_dir;

/// A batch oplock on a file: who opens the file after this waits until it is given back.
pub(crate) type Held = (Owned<HANDLE>, Owned<HANDLE>, Box<OVERLAPPED>);

pub(crate) fn hold(path: &Path) -> Option<Held> {
    let path = crate::single::wide(path);
    unsafe {
        let event = Owned::new(CreateEventW(None, true, false, None).unwrap());
        let mut o = Box::new(OVERLAPPED {
            hEvent: *event,
            ..Default::default()
        });
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let (path, read) = (PCWSTR(path.as_ptr()), GENERIC_READ.0);
        let flags = FILE_FLAG_OVERLAPPED;
        let file = CreateFileW(path, read, share, None, OPEN_EXISTING, flags, None);
        let file = Owned::new(file.unwrap());
        let code = FSCTL_REQUEST_BATCH_OPLOCK;
        let asked = DeviceIoControl(*file, code, None, 0, None, 0, None, Some(&mut *o));
        let taken = asked.unwrap_err().code() == ERROR_IO_PENDING.to_hresult();
        taken.then_some((file, event, o))
    }
}

/// Makes a junction, which needs no rights.
pub(crate) fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([link, to])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().into()
}

fn read(path: &str) -> Result<(Vec<u8>, String)> {
    use std::io::Read as _;
    let (mut file, real) = local(path, 7)?;
    let mut all = Vec::new();
    file.read_to_end(&mut all)?;
    Ok((all, real))
}

#[test]
fn links_on_this_pc_are_followed() {
    let dir = test_dir("open-links");
    let there = dir.join("version 1").join("bin");
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("a.exe"), b"hello").unwrap();
    junction(&dir.join("now"), &dir.join("version 1"));
    junction(&dir.join("again"), &dir.join("now"));
    for start in ["version 1", "now", "again", "NOW"] {
        let (all, real) = read(&text(&dir.join(start).join(r"bin\a.exe"))).unwrap();
        assert_eq!(all, b"hello");
        assert_eq!(
            real.to_lowercase(),
            text(&there.join("a.exe")).to_lowercase()
        );
    }
    let odd = text(&there).replace(r"version 1\bin", r"now/.\bin\..\bin");
    assert_eq!(read(&(odd + r"\a.exe")).unwrap().0, b"hello");
    assert!(look(&text(&there)).unwrap().is_dir());
    let gone = read(&text(&there.join("b.exe"))).unwrap_err();
    assert_eq!(gone.kind(), ErrorKind::NotFound);
    let gone = read(&text(&dir.join(r"nowhere\b.exe"))).unwrap_err();
    assert_eq!(gone.kind(), ErrorKind::NotFound);
    // Two that lead to each other.
    junction(&dir.join("x"), &dir.join("y"));
    junction(&dir.join("y"), &dir.join("x"));
    assert!(read(&text(&dir.join(r"x\a.exe"))).is_err());
    for link in ["now", "again", "x", "y"] {
        std::fs::remove_dir(dir.join(link)).unwrap();
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Making such a link needs a right, which a build machine has.
#[test]
fn links_to_the_network_are_not() {
    let dir = test_dir("open-net");
    let (folder, file, beside) = (dir.join("share"), dir.join("a.exe"), dir.join("b.exe"));
    std::fs::write(dir.join("real.exe"), b"hello").unwrap();
    if symlink_dir(r"\\localhost\C$\Windows", &folder).is_ok() {
        symlink_file(r"\\localhost\C$\Windows\notepad.exe", &file).unwrap();
        symlink_file("real.exe", &beside).unwrap();
        for path in [folder.join("notepad.exe"), file.clone()] {
            assert_eq!(
                read(&text(&path)).unwrap_err().kind(),
                ErrorKind::Unsupported
            );
            assert_eq!(
                look(&text(&path)).unwrap_err().kind(),
                ErrorKind::Unsupported
            );
        }
        assert_eq!(read(&text(&beside)).unwrap().0, b"hello");
        std::fs::remove_dir(&folder).unwrap();
    } else {
        println!("no right to make such links");
    }
    for path in [
        r"\\localhost\C$\x.exe",
        r"\\?\UNC\localhost\C$\x.exe",
        "x.exe",
        r"\x.exe",
    ] {
        assert_eq!(
            read(path).unwrap_err().kind(),
            ErrorKind::Unsupported,
            "{path}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// What Windows stores for a link, so that the reading of it is tested without the right to make one.
#[test]
fn where_a_link_leads() {
    let link = |tag: u32, flags: Option<u32>, to: &str| {
        let to: Vec<u8> = to.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut b = tag.to_le_bytes().to_vec();
        for n in [0, 0, 0, to.len() as u16, 0, 0] {
            b.extend(n.to_le_bytes());
        }
        b.extend(flags.map(u32::to_le_bytes).into_iter().flatten());
        b.extend(to);
        b
    };
    let full = |s: &str| Some(Target::Full(s.into()));
    let of = |b: &[u8]| lead(b).map_err(|e| e.kind());
    assert_eq!(
        of(&link(JUNCTION, None, r"\??\D:\x y")),
        Ok(full(r"D:\x y"))
    );
    assert_eq!(of(&link(SYMLINK, Some(0), r"\??\C:\x")), Ok(full(r"C:\x")));
    let volume = r"\??\Volume{1}\";
    assert_eq!(
        of(&link(JUNCTION, None, volume)),
        Ok(full(r"\\?\Volume{1}\"))
    );
    let beside = of(&link(SYMLINK, Some(1), r"..\x"));
    assert_eq!(beside, Ok(Some(Target::Beside(r"..\x".into()))));
    let net = of(&link(SYMLINK, Some(0), r"\??\UNC\evil\share\x"))
        .unwrap()
        .unwrap();
    let Target::Full(net) = net else {
        panic!("{net:?}")
    };
    assert_eq!(split(&net).unwrap_err().kind(), ErrorKind::Unsupported);
    let no = Err(ErrorKind::Unsupported);
    assert_eq!(of(&link(SYMLINK, Some(1), r"\x")), no);
    assert_eq!(of(&link(SYMLINK, Some(0), r"\Device\Mup\evil\x")), no);
    let whole = link(SYMLINK, Some(0), r"\??\C:\x");
    for n in 0..whole.len() {
        assert!(of(&whole[..n]).is_err(), "{n}");
    }
}

/// Windows can keep a program compressed, which it does through the same mechanism as links.
#[test]
fn a_compressed_program_is_read_as_usual() {
    let dir = test_dir("open-compact");
    let file = dir.join("a.exe");
    let bytes = vec![7u8; 300_000];
    std::fs::write(&file, &bytes).unwrap();
    let done = Command::new("compact")
        .args(["/c", "/exe:xpress4k"])
        .arg(&file)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&done.stdout));
    assert!(read(&text(&file)).unwrap().0 == bytes);
    let _ = std::fs::remove_dir_all(dir);
}

/// A program that holds an oplock on its own file would keep any other open waiting for good.
#[test]
fn a_file_that_makes_others_wait_is_refused_at_once() {
    let dir = test_dir("open-held");
    let file = dir.join("a.exe");
    std::fs::write(&file, b"hello").unwrap();
    let held = hold(&file).unwrap();
    assert_eq!(look(&text(&file)).unwrap().len(), 5);
    let kind = read(&text(&file)).unwrap_err().kind();
    assert!(!matches!(
        kind,
        ErrorKind::NotFound | ErrorKind::Unsupported
    ));
    drop(held);
    assert_eq!(read(&text(&file)).unwrap().0, b"hello");
    let _ = std::fs::remove_dir_all(dir);
}
