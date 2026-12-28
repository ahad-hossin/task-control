//! Path to app: ID, name, publisher, type, icon pixels. T8.
//!
//! File names and version information come from any program on the PC and this process runs elevated, so both are
//! untrusted: every length is bounded, and every name passes through `clean` before it is stored or shown. Nothing
//! here checks a signature, so a name or publisher is only what the file claims (phase 2 verifies the signer).

use std::collections::HashMap;
use std::fs::Metadata;
use std::mem::{size_of, ManuallyDrop};
use std::os::windows::fs::MetadataExt;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, BOOL, GUID, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, S_OK, TRUE};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_SHARE_READ,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, SHDefExtractIconW, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumWindows, FindWindowExW, GetClassNameW, GetIconInfo, GetWindow,
    GetWindowThreadProcessId, InternalGetWindowText, IsHungAppWindow, IsWindowVisible, GW_OWNER,
    HICON, ICONINFO,
};

use crate::control::defender;
use crate::db::{AppRow, StoredFacts};
use crate::facts::{Facts, Sign};
use crate::open;

/// Longest stored name or publisher, in characters.
pub(crate) const MAX_NAME: usize = 128;
/// UTF-16 units read from one version string before cleaning.
const MAX_TEXT_UNITS: usize = 1024;
/// Larger version blocks are not read. A real one is a few KiB.
const MAX_VERSION_BYTES: u32 = 512 * 1024;
/// Largest icon edge `icon_bgra` accepts.
const MAX_ICON_PX: u32 = 256;

// The upper-case table Windows itself uses for ordinal, case-ignoring comparison of names.
windows::core::link!("ntdll.dll" "system" fn RtlUpcaseUnicodeChar(c: u16) -> u16);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppKind {
    App,
    Background,
    Windows,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct AppMeta {
    pub path: String,
    pub name: String,
    /// The company the file claims to be from. Proves nothing: show `by`.
    pub publisher: String,
    pub sign: Sign,
    /// Name in the certificate, only when `sign` is `Valid`.
    pub signer: String,
    /// Store package family name, or empty.
    pub package: String,
    /// Made to show windows, as the last process of it said, and not for a console. Not stored.
    pub gui: bool,
    /// Unix seconds; 0 while the history file is not open. `last_seen` is when the first process
    /// started or the last one ended.
    pub first_seen: i64,
    pub last_seen: i64,
}

impl AppMeta {
    /// Who the app is from: the signer if that is verified, "Unsigned" if there is no valid
    /// signature, else the company the file claims.
    pub fn by(&self) -> &str {
        match self.sign {
            Sign::Valid if !self.signer.is_empty() => &self.signer,
            Sign::None | Sign::Bad => t!("Unsigned"),
            _ => &self.publisher,
        }
    }
}

/// The path of the process in which Windows keeps memory that it has packed. It is no app.
pub const COMPRESSED: &str = "Memory Compression"; // lang: no
/// A name like that of any app: it goes into the history too, so it is the same in every language.
const COMPRESSED_NAME: &str = "Windows (compressed memory)"; // lang: no

/// App IDs by path, compared without case. Lives behind a mutex in `recorder::Shared`.
///
/// A path is a Win32 path, or a bare image name for a process whose path cannot be read (System, Registry,
/// Memory Compression). Until `set_info` is called, the name is the file name without its extension.
#[derive(Default)]
pub struct Registry {
    ids: HashMap<Box<[u16]>, u32>,
    metas: HashMap<u32, AppMeta>,
    new: Vec<(u32, String)>,
    max: u32,
    changes: u32,
}

impl Registry {
    /// Goes up when there is another app, or something new is known about one other than when it
    /// was last seen.
    pub fn changes(&self) -> u32 {
        self.changes
    }

    /// Fills the registry from `Db::load_apps` at start.
    pub fn load(&mut self, apps: Vec<AppRow>) {
        self.changes += 1;
        for (id, path, name, publisher) in apps {
            self.ids.entry(fold(&path)).or_insert(id);
            self.max = self.max.max(id);
            let name = name
                .map(|n| clean(&n, MAX_NAME))
                .filter(|n| !n.is_empty() && path != COMPRESSED)
                .unwrap_or_else(|| stem_name(&path));
            let publisher = clean(&publisher.unwrap_or_default(), MAX_NAME);
            self.metas.insert(
                id,
                AppMeta {
                    path,
                    name,
                    publisher,
                    ..AppMeta::default()
                },
            );
        }
    }

    /// Existing ID for the path, or the next free one.
    pub fn intern(&mut self, path: &str) -> u32 {
        let key = fold(path);
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        self.max += 1;
        self.changes += 1;
        let id = self.max;
        self.ids.insert(key, id);
        self.metas.insert(
            id,
            AppMeta {
                path: path.to_string(),
                name: stem_name(path),
                ..AppMeta::default()
            },
        );
        self.new.push((id, path.to_string()));
        id
    }

    /// IDs and paths created by `intern` since the last call. The sampler sends each as `WriterMsg::NewApp`.
    pub fn take_new(&mut self) -> Vec<(u32, String)> {
        std::mem::take(&mut self.new)
    }

    pub fn meta(&self, id: u32) -> Option<&AppMeta> {
        self.metas.get(&id)
    }

    /// A process of it has started.
    pub fn set_gui(&mut self, id: u32, gui: bool) {
        if let Some(m) = self.metas.get_mut(&id).filter(|m| m.gui != gui) {
            m.gui = gui;
            self.changes += 1;
        }
    }

    /// Stores the name and publisher the writer thread resolved.
    pub fn set_info(&mut self, id: u32, name: &str, publisher: &str) {
        self.changes += 1;
        if let Some(m) = self.metas.get_mut(&id) {
            let name = clean(name, MAX_NAME);
            m.name = if name.is_empty() || m.path == COMPRESSED {
                stem_name(&m.path)
            } else {
                name
            };
            m.publisher = clean(publisher, MAX_NAME);
        }
    }

    /// Stores what the writer's helper thread has read from the file.
    pub fn set_facts(&mut self, id: u32, facts: &Facts) {
        self.set_info(id, &facts.name, &facts.company);
        if let Some(m) = self.metas.get_mut(&id) {
            m.sign = facts.sign;
            m.signer = clean(&facts.signer, MAX_NAME);
            m.package = clean(&facts.package, MAX_NAME);
        }
    }

    /// Adds what the file holds about the apps, once it is open. Nothing here is newer than what
    /// this run knows already.
    pub fn load_facts(&mut self, rows: &[StoredFacts]) {
        self.changes += 1;
        for r in rows {
            let Some(m) = self.metas.get_mut(&r.id) else {
                continue;
            };
            if m.sign == Sign::Unknown {
                m.sign = r.sign;
                m.signer = clean(&r.signer, MAX_NAME);
                m.package = clean(&r.package, MAX_NAME);
            }
            m.first_seen = r.first_seen;
            m.last_seen = m.last_seen.max(r.last_seen);
        }
    }

    /// The app's first process has started or its last one has ended.
    pub fn saw(&mut self, id: u32, now: i64) {
        if let Some(m) = self.metas.get_mut(&id) {
            if m.first_seen == 0 {
                m.first_seen = now;
            }
            m.last_seen = now;
        }
    }

    /// Every ID and path, for re-inserting after a database recovery.
    pub fn all(&self) -> Vec<(u32, String)> {
        let mut v: Vec<_> = self
            .metas
            .iter()
            .map(|(&id, m)| (id, m.path.clone()))
            .collect();
        v.sort_unstable();
        v
    }
}

/// Key under which two paths that differ only in case are equal, by Windows' rules and not Rust's.
pub(crate) fn fold(path: &str) -> Box<[u16]> {
    path.encode_utf16()
        // SAFETY: a pure table lookup in ntdll.
        .map(|c| unsafe { RtlUpcaseUnicodeChar(c) })
        .collect()
}

/// Characters that draw nothing or reorder their neighbours. Not a complete list of look-alikes.
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{180E}' | '\u{2800}' | '\u{3164}' | '\u{FEFF}'
        | '\u{FFA0}'
        | '\u{200B}'..='\u{200F}'   // zero width, left-to-right and right-to-left marks
        | '\u{202A}'..='\u{202E}'   // direction embeddings and overrides
        | '\u{2060}'..='\u{206F}'   // word joiner, direction isolates
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{E0000}'..='\u{E007F}')
}

/// A name safe to store and show: no control or hidden characters, single spaces, at most `max` characters.
pub(crate) fn clean(s: &str, max: usize) -> String {
    let mut out = String::new();
    let (mut n, mut gap) = (0, false);
    for c in s.chars() {
        if c.is_whitespace() {
            gap = n > 0;
        } else if !c.is_control() && !hidden(c) {
            if n + usize::from(gap) >= max {
                break;
            }
            if gap {
                out.push(' ');
                n += 1;
                gap = false;
            }
            out.push(c);
            n += 1;
        }
    }
    out
}

/// File name without folder and extension, cleaned. Never empty.
fn stem_name(path: &str) -> String {
    if path == COMPRESSED {
        return COMPRESSED_NAME.into();
    }
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = match file.rfind('.') {
        Some(i) if i > 0 => &file[..i],
        _ => file,
    };
    let name = clean(stem, MAX_NAME);
    if name.is_empty() {
        // In the history too, as `COMPRESSED_NAME`.
        "Unnamed".to_string() // lang: no
    } else {
        name
    }
}

/// A full drive or network path. Bare names are never given to a file function, which would search for them.
pub(crate) fn is_file_path(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(r"\\") || (b.len() > 3 && b[0].is_ascii_alphabetic() && &b[1..3] == b":\\")
}

/// NUL-terminated UTF-16. `None` if the path holds a NUL, which would cut it short.
pub(crate) fn wide(path: &str) -> Option<Vec<u16>> {
    (!path.contains('\0')).then(|| path.encode_utf16().chain([0]).collect())
}

/// File size and modified time (Unix seconds), or `None` for a bare name or a file that cannot be read.
///
/// A program that updates itself in place keeps its path: compare this with what `resolve_info` returned and call
/// `resolve_info` again when either value differs.
///
/// May block for many seconds (disconnected network drive, sleeping disk). Writer thread only, never under a lock.
pub fn file_stamp(path: &str) -> Option<(u64, i64)> {
    if !is_file_path(path) {
        return None;
    }
    stamp_of(&open::look(path).ok()?)
}

/// The same from the metadata of an open file. `None` for a folder.
pub(crate) fn stamp_of(md: &Metadata) -> Option<(u64, i64)> {
    md.is_file()
        .then(|| (md.len(), md.modified().map_or(0, unix)))
}

/// Unix seconds; 0 for a time before 1970.
pub(crate) fn unix(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// True when the content is not on this PC, as with OneDrive's online-only files: reading it would download it.
pub(crate) fn is_remote(md: &Metadata) -> bool {
    let away = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    md.file_attributes() & away.0 != 0
}

/// Name, publisher, file size and modified time (Unix seconds) from the file's version information.
///
/// The name is `FileDescription`, or the file name without extension. The publisher is `CompanyName`, or empty.
/// Both are what the file claims: nothing is verified. A bare name or an unreadable file gives size and time 0.
///
/// May block for many seconds (disconnected network drive, sleeping disk). Writer thread only, never under a lock
/// and never from the sampler or the window.
pub fn resolve_info(path: &str) -> (String, String, u64, i64) {
    let Some((size, mtime)) = file_stamp(path) else {
        return (stem_name(path), String::new(), 0, 0);
    };
    let (name, publisher) = version_block(path)
        .map(|b| version_strings(&b))
        .unwrap_or_default();
    let name = if name.is_empty() {
        stem_name(path)
    } else {
        name
    };
    (name, publisher, size, mtime)
}

/// The file's raw version resource. Windows loads the file as data only; nothing in it runs.
pub(crate) fn version_block(path: &str) -> Option<Vec<u8>> {
    // Windows opens it once more, by its name. Meanwhile nobody can put a link in its place, nor
    // have anything open that would make that wait.
    let (held, path) = open::local(path, FILE_SHARE_READ.0).ok()?;
    if is_remote(&held.metadata().ok()?) {
        return None;
    }
    let w = wide(&path)?;
    let p = PCWSTR(w.as_ptr());
    // SAFETY: `w` is NUL-terminated and outlives both calls; the buffer is `len` bytes.
    unsafe {
        let len = GetFileVersionInfoSizeW(p, None);
        if len == 0 || len > MAX_VERSION_BYTES {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        GetFileVersionInfoW(p, None, len, buf.as_mut_ptr().cast()).ok()?;
        Some(buf)
    }
}

/// One node of a version resource, as byte offsets into the block. All offsets are inside the block.
#[derive(Clone, Copy)]
struct Node {
    key: (usize, usize),
    val: (usize, usize),
    kids: usize,
    end: usize,
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]) as usize)
}

/// Reads the node at `at`. Its stated lengths are clamped to `limit`, the end of its parent.
fn node(b: &[u8], at: usize, limit: usize) -> Option<Node> {
    let limit = limit.min(b.len());
    let len = u16_at(b, at)?;
    if len < 6 || at + 6 > limit {
        return None;
    }
    let end = (at + len).min(limit);
    let val_len = u16_at(b, at + 2)?;
    let text = u16_at(b, at + 4)? == 1;
    let mut k = at + 6;
    loop {
        if k + 2 > end {
            return None; // key without an end
        }
        if b[k] == 0 && b[k + 1] == 0 {
            break;
        }
        k += 2;
    }
    let val = align4(k + 2).min(end);
    let val_end = (val + if text { val_len * 2 } else { val_len }).min(end);
    Some(Node {
        key: (at + 6, k),
        val: (val, val_end),
        kids: align4(val_end).min(end),
        end,
    })
}

/// Children of `p`. Each step moves forward by at least 6 bytes, so it ends.
fn kids<'a>(b: &'a [u8], p: &Node) -> impl Iterator<Item = Node> + 'a {
    let (mut at, end) = (p.kids, p.end);
    std::iter::from_fn(move || {
        let n = node(b, at, end)?;
        at = align4(n.end);
        Some(n)
    })
}

/// UTF-16 text in `b[from..to]`, up to the first NUL and `MAX_TEXT_UNITS`.
fn text(b: &[u8], (from, to): (usize, usize)) -> String {
    let units: Vec<u16> = b[from..to]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .take(MAX_TEXT_UNITS)
        .collect();
    String::from_utf16_lossy(&units)
}

fn find(b: &[u8], p: &Node, key: &str) -> Option<Node> {
    kids(b, p).find(|n| text(b, n.key).eq_ignore_ascii_case(key))
}

/// `FileDescription` and `CompanyName`.
fn version_strings(b: &[u8]) -> (String, String) {
    let [name, company] = version_texts(b, ["FileDescription", "CompanyName"]);
    (name, company)
}

/// These strings of a version resource, cleaned, each empty when missing. The string table is
/// the one named by the first `Translation` entry, or else the first table. `b` is untrusted: no length in it is
/// believed past the end of its parent or of `b`.
pub(crate) fn version_texts<const N: usize>(b: &[u8], keys: [&str; N]) -> [String; N] {
    let none = || keys.map(|_| String::new());
    let Some(root) = node(b, 0, b.len()) else {
        return none();
    };
    let Some(tables) = find(b, &root, "StringFileInfo") else {
        return none();
    };
    let table = find(b, &root, "VarFileInfo")
        .and_then(|v| find(b, &v, "Translation")) // lang: no
        .and_then(|t| {
            let v = &b[t.val.0..t.val.1];
            Some((u16_at(v, 0)?, u16_at(v, 2)?))
        })
        .and_then(|(lang, page)| find(b, &tables, &format!("{lang:04X}{page:04X}")))
        .or_else(|| kids(b, &tables).next());
    // A string has no children, so its value runs to the end of its node whatever its value length claims.
    keys.map(|key| {
        table
            .and_then(|t| find(b, &t, key))
            .map(|n| clean(&text(b, (n.val.0, n.end)), MAX_NAME))
            .unwrap_or_default()
    })
}

struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the icon is ours and is destroyed once.
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the bitmap is ours, selected into no DC, and is deleted once.
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }
}

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the DC is ours and is deleted once.
            let _ = unsafe { DeleteDC(self.0) };
        }
    }
}

/// Top-down 32-bit pixels of a bitmap that is exactly `px` by `px`.
fn bitmap_bits(dc: HDC, bmp: HBITMAP, px: u32) -> Option<Vec<u8>> {
    if bmp.is_invalid() {
        return None;
    }
    let mut bm = BITMAP::default();
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: px as i32,
            biHeight: -(px as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = vec![0u8; (px * px * 4) as usize];
    // SAFETY: `bm` has the size passed; `bits` holds `px` rows of `px` 32-bit pixels, as `info` describes.
    unsafe {
        let got = GetObjectW(
            bmp.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        );
        if got == 0 || bm.bmWidth != px as i32 || bm.bmHeight != px as i32 {
            return None;
        }
        let rows = GetDIBits(
            dc,
            bmp,
            0,
            px,
            Some(bits.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        (rows == px as i32).then_some(bits)
    }
}

/// Premultiplied BGRA pixels, `px * px * 4` bytes. `None` for a bare name, a file without an icon, or `px`
/// outside 1 to 256.
///
/// Reads the file, so it may block for many seconds (disconnected network drive, sleeping disk). Never call it
/// under a lock. Every icon, bitmap and DC it creates is released on every path.
pub fn icon_bgra(path: &str, px: u32) -> Option<Vec<u8>> {
    if !(1..=MAX_ICON_PX).contains(&px) || !is_file_path(path) {
        return None;
    }
    let w = wide(path)?;
    let mut h = HICON::default();
    // SAFETY: `w` is NUL-terminated; every handle received goes straight into a guard that releases it.
    unsafe {
        let hr = SHDefExtractIconW(PCWSTR(w.as_ptr()), 0, 0, Some(&mut h), None, px);
        let icon = Icon(h);
        if hr != S_OK || icon.0.is_invalid() {
            return None;
        }
        let mut info = ICONINFO::default();
        GetIconInfo(icon.0, &mut info).ok()?;
        let (color, mask) = (Bitmap(info.hbmColor), Bitmap(info.hbmMask));
        let dc = Dc(CreateCompatibleDC(None));
        if dc.0.is_invalid() {
            return None;
        }
        // shortcut: a black-and-white icon has no colour bitmap and gives None, upgrade if such apps matter.
        let mut bgra = bitmap_bits(dc.0, color.0, px)?;
        if bgra.chunks_exact(4).all(|p| p[3] == 0) {
            // No alpha channel: the mask says which pixels are see-through (white).
            let m = bitmap_bits(dc.0, mask.0, px)?;
            for (p, m) in bgra.chunks_exact_mut(4).zip(m.chunks_exact(4)) {
                p[3] = if m[0] == 0 { 255 } else { 0 };
            }
        }
        for p in bgra.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
        Some(bgra)
    }
}

thread_local! {
    // shortcut: COM stays initialised on the calling thread and the manager is never released, so nothing is torn
    // down while a thread exits. Fine for the one window thread, upgrade if short-lived threads call this.
    static DESKTOPS: ManuallyDrop<Option<IVirtualDesktopManager>> = ManuallyDrop::new(unsafe {
        // SAFETY: plain COM start-up. A thread already in another mode keeps it and can still create the object.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_INPROC_SERVER).ok()
    });
}

/// A cloaked window counts only if it is cloaked for being on another virtual desktop. A suspended Store app's
/// window is cloaked too, but belongs to no desktop or to the current one.
fn on_other_desktop(hwnd: HWND) -> bool {
    DESKTOPS.with(|d| {
        d.as_ref().is_some_and(|d| {
            // SAFETY: COM calls on the thread that created the object.
            unsafe {
                d.GetWindowDesktopId(hwnd)
                    .is_ok_and(|id| id != GUID::zeroed())
                    && d.IsWindowOnCurrentVirtualDesktop(hwnd)
                        .is_ok_and(|on| !on.as_bool())
            }
        })
    })
}

/// The windows of a process.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Shown {
    /// Of the first one, which is the one used last.
    pub title: String,
    /// One of them has not answered Windows for 5 seconds.
    pub hung: bool,
}

/// The process to credit for a top-level window, or `None` if the window does not make its process an app.
fn window_pid(hwnd: HWND) -> Option<u32> {
    // SAFETY: window queries with buffers of the stated size. None of them sends a message, so a hung window
    // cannot stall us.
    unsafe {
        let mut title = [0u16; 2];
        let mut cloaked = 0u32;
        if !IsWindowVisible(hwnd).as_bool()
            || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid())
            || InternalGetWindowText(hwnd, &mut title) <= 0
        {
            return None;
        }
        let is_cloaked = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0;
        if is_cloaked && !on_other_desktop(hwnd) {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).clamp(0, 64) as usize;
        // A Store app draws inside a frame owned by ApplicationFrameHost: the app is the frame's core window.
        let target = if String::from_utf16_lossy(&class[..n]) == "ApplicationFrameWindow" {
            FindWindowExW(
                Some(hwnd),
                None,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
            .ok()?
        } else {
            hwnd
        };
        let mut pid = 0;
        GetWindowThreadProcessId(target, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

/// Processes that own a visible, unowned, titled top-level window.
///
/// Cloaked windows are left out, except those on another virtual desktop. A Store app's window is credited to
/// the app, not to ApplicationFrameHost. Call it from the window thread, and only while the window is open.
pub fn windows_now() -> HashMap<u32, Shown> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the map below, alive for the whole `EnumWindows` call.
        let pids = unsafe { &mut *(lp.0 as *mut HashMap<u32, Shown>) };
        if let Some(pid) = window_pid(hwnd) {
            let shown = pids.entry(pid).or_default();
            // SAFETY: as in `window_pid`.
            shown.hung |= unsafe { IsHungAppWindow(hwnd) }.as_bool();
            if shown.title.is_empty() {
                let mut title = [0u16; 200];
                // SAFETY: as in `window_pid`.
                let n = unsafe { InternalGetWindowText(hwnd, &mut title) };
                let title = String::from_utf16_lossy(&title[..n.clamp(0, 200) as usize]);
                shown.title = clean(&title, 120);
            }
        }
        TRUE
    }
    let mut pids = HashMap::new();
    // SAFETY: the callback runs only during this call, on this thread.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut pids as isize)) };
    pids
}

/// The Windows folder without a trailing backslash, or empty if it cannot be read.
pub(crate) fn windows_dir() -> &'static str {
    static DIR: OnceLock<String> = OnceLock::new();
    DIR.get_or_init(|| {
        let mut buf = [0u16; 260];
        // SAFETY: the buffer length is passed with it.
        let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
        let dir = String::from_utf16_lossy(buf.get(..n).unwrap_or_default());
        dir.trim_end_matches('\\').to_string()
    })
}

/// Whether `path` is inside folder `dir`, without case. A path that climbs out with `..` is not.
pub(crate) fn under(path: &str, dir: &str) -> bool {
    let (p, d) = (fold(path), fold(dir));
    !d.is_empty()
        && p.len() > d.len()
        && p[..d.len()] == d[..]
        && p[d.len()] == u16::from(b'\\')
        && !path.split(['\\', '/']).any(|part| part == "..")
}

/// What Windows signs its own programs with. `Microsoft Corporation` is also on Office and the like, and
/// the publisher of "Hardware Compatibility" only passes on the drivers of others.
const SIGNERS: [&str; 2] = ["Microsoft Windows", "Microsoft Windows Publisher"]; // lang: no
/// The parts of the kernel, which have no file.
const KERNEL: [&str; 4] = ["System", "Registry", "Secure System", COMPRESSED]; // lang: no
/// The folders in that of Windows that its programs start from. Any other is no proof: users can write to
/// `Temp`, `Tasks`, `tracing` and more.
const FOLDERS: [&str; 9] = [
    "System32",
    "SysWOW64",
    "SystemApps",
    "ImmersiveControlPanel",
    "WinSxS",
    "servicing",
    "Microsoft.NET",
    "PrintDialog",
    "UUS",
];
/// Folders in System32 and SysWOW64 that users can write to, or to a folder in them.
// lang: no
const WRITABLE: [&str; 6] = [
    "Com",
    "FxsTmp",
    "Microsoft",
    "spool",
    "Tasks",
    "Tasks_Migrated",
];
/// The desktop, the taskbar and what belongs to them. Nobody has opened their windows.
const SHELL: [&str; 11] = [
    "ApplicationFrameHost",
    "explorer",
    "LockApp",
    "SearchApp",
    "SearchHost",
    "ShellExperienceHost",
    "ShellHost",
    "sihost",
    "StartMenuExperienceHost",
    "TextInputHost",
    "WidgetBoard",
];
/// These run what somebody else has written, which is a usual way to hide.
const HOSTS: [&str; 7] = [
    "cmd",
    "cscript",
    "mshta",
    "powershell",
    "regsvr32",
    "rundll32",
    "wscript",
];

/// More of them, also from others than Windows.
const RUNTIMES: [&str; 22] = [
    "bash",
    "bun",
    "deno",
    "dllhost",
    "dotnet",
    "java",
    "javaw",
    "msbuild",
    "msiexec",
    "node",
    "perl",
    "php",
    "powershell_ise",
    "pwsh",
    "py",
    "pyw",
    "ruby",
    "sh",
    "svchost",
    "taskhostw",
    "wmiprvse",
    "wsl",
];

/// This program runs what others give it, so its signature says nothing about what it does. By its
/// name only, which is enough for a warning.
pub(crate) fn runs_others(path: &str) -> bool {
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |f| f.0).to_lowercase();
    // `python3.12.exe`
    HOSTS.contains(&&*stem) || RUNTIMES.contains(&&*stem) || stem.starts_with("python")
}

/// Whether users cannot put a program where this one is. Without case for ASCII only: a path that is
/// written in another way is not known.
fn windows_place(meta: &AppMeta) -> bool {
    let below = |dir: &str| {
        let (start, rest) = meta.path.split_at_checked(dir.len())?;
        let rest = rest.strip_prefix('\\')?;
        // A colon is a stream of another file, or of a folder.
        let odd = rest.contains(['/', ':']) || rest.split('\\').any(|part| part == "..");
        (!dir.is_empty() && !odd && start.eq_ignore_ascii_case(dir)).then_some(rest)
    };
    let one_of = |all: &[&str], name: &str| all.iter().any(|a| a.eq_ignore_ascii_case(name));
    if let Some(rest) = below(windows_dir()) {
        let mut parts = rest.split('\\');
        let (first, second, third) = (parts.next(), parts.next(), parts.next());
        return match (first, second) {
            (_, None) => true, // in the folder of Windows itself
            (Some(folder), Some(name)) => {
                one_of(&FOLDERS, folder) && !(third.is_some() && one_of(&WRITABLE, name))
            }
            _ => false,
        };
    }
    // `facts` gives a package only to a file in the `WindowsApps` of Windows.
    !meta.package.is_empty() || defender().iter().any(|dir| below(dir).is_some())
}

/// `Windows` for the own work of Windows, which the lists can leave out: a part of the kernel, or a program
/// with a valid signature of Windows in a place where users cannot write. Else `App` with a window and
/// `Background` without. A window that the user has opened makes a program of Windows an `App` too.
///
/// This is the one rule for what the user is told to be Windows. Neither a folder, a name nor a claimed
/// company is enough, so what only looks like Windows stays in sight.
pub fn kind(meta: &AppMeta, has_window: bool) -> AppKind {
    let windows = if meta.path.contains('\\') {
        let file = meta.path.rsplit('\\').next().unwrap_or_default();
        let is = |names: &[&str]| {
            let stem = file.rsplit_once('.').map_or(file, |f| f.0);
            names.iter().any(|n| n.eq_ignore_ascii_case(stem))
        };
        meta.sign == Sign::Valid
            && SIGNERS.contains(&meta.signer.as_str())
            && !is(&HOSTS)
            && (!has_window || is(&SHELL))
            && windows_place(meta)
    } else {
        KERNEL.contains(&meta.path.as_str())
    };
    match (windows, has_window) {
        (true, _) => AppKind::Windows,
        (false, true) => AppKind::App,
        (false, false) => AppKind::Background,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    };

    fn cmd_exe() -> String {
        format!(r"{}\System32\cmd.exe", windows_dir())
    }

    fn temp_file(name: &str, bytes: &[u8]) -> String {
        let dir = std::env::temp_dir().join(format!("taskcontrol-apps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_str().unwrap().to_string()
    }

    // Version resource builder. `value` is raw bytes; `text` picks the unit of the value length.
    fn vnode(key: &str, text: bool, value: &[u8], kids: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0u8; 6];
        b.extend(key.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        b.resize(align4(b.len()), 0);
        b.extend(value);
        for k in kids {
            b.resize(align4(b.len()), 0);
            b.extend(k);
        }
        let val_len = if text { value.len() / 2 } else { value.len() };
        let len = b.len() as u16;
        b[0..2].copy_from_slice(&len.to_le_bytes());
        b[2..4].copy_from_slice(&(val_len as u16).to_le_bytes());
        b[4..6].copy_from_slice(&u16::from(text).to_le_bytes());
        b
    }

    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn vstr(key: &str, value: &str) -> Vec<u8> {
        vnode(key, true, &utf16z(value), &[])
    }

    fn vtable(lang: &str, name: &str, publisher: &str) -> Vec<u8> {
        vnode(
            lang,
            true,
            &[],
            &[
                vstr("CompanyName", publisher),
                vstr("FileDescription", name),
            ],
        )
    }

    fn vblock(tables: &[Vec<u8>], translation: Option<[u16; 2]>) -> Vec<u8> {
        let mut top = vec![vnode("StringFileInfo", true, &[], tables)];
        if let Some([lang, page]) = translation {
            let v: Vec<u8> = [lang, page]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect();
            top.push(vnode(
                "VarFileInfo",
                true,
                &[],
                &[vnode("Translation", false, &v, &[])],
            ));
        }
        vnode("VS_VERSION_INFO", false, &[0u8; 52], &top)
    }

    #[test]
    fn info_of_cmd() {
        let (name, publisher, size, mtime) = resolve_info(&cmd_exe());
        assert_eq!(publisher, "Microsoft Corporation");
        assert!(!name.is_empty() && name != "cmd");
        assert!(size > 0 && mtime > 0);
    }

    #[test]
    fn info_without_version_data() {
        let p = temp_file("Plain Tool.exe", b"not a program");
        assert_eq!(
            resolve_info(&p),
            (
                "Plain Tool".into(),
                String::new(),
                13,
                file_stamp(&p).unwrap().1
            )
        );
        // Updated in place: same path, new stamp.
        let before = file_stamp(&p);
        std::fs::write(&p, b"a longer program").unwrap();
        assert_ne!(file_stamp(&p), before);
    }

    #[test]
    fn info_never_opens_bare_names() {
        for name in [
            "System",
            "Registry",
            "Memory Compression",
            "cmd.exe",
            r"..\cmd.exe",
            "",
        ] {
            let (_, publisher, size, mtime) = resolve_info(name);
            assert_eq!((publisher.as_str(), size, mtime), ("", 0, 0), "{name}");
            assert_eq!(file_stamp(name), None);
            assert_eq!(icon_bgra(name, 20), None);
        }
        assert_eq!(resolve_info(COMPRESSED).0, COMPRESSED_NAME);
        // Also when an earlier version has stored the name.
        let mut r = Registry::default();
        r.load(vec![(1, COMPRESSED.into(), Some(COMPRESSED.into()), None)]);
        assert_eq!(r.meta(1).unwrap().name, COMPRESSED_NAME);
        assert_eq!(resolve_info("MsMpEng.exe").0, "MsMpEng");
        // A NUL would cut the path short at the Windows call.
        assert_eq!(wide("C:\\a\0b.exe"), None);
        assert_eq!(resolve_info("C:\\Windows\\System32\\cmd.exe\0.txt").2, 0);
    }

    #[test]
    fn registry_ids() {
        let mut r = Registry::default();
        r.load(vec![
            (
                4,
                r"C:\Old\app.exe".into(),
                Some("Old\u{202E} App".into()),
                None,
            ),
            (9, "System".into(), None, None),
        ]);
        assert_eq!(r.intern(r"c:\old\APP.EXE"), 4);
        assert_eq!(r.meta(4).unwrap().name, "Old App");
        assert_eq!(r.meta(9).unwrap().name, "System");
        assert!(r.take_new().is_empty());

        let a = r.intern(r"C:\A\b.exe");
        assert_eq!(a, 10);
        assert_eq!(r.intern(r"c:\a\B.EXE"), a);
        // Windows' case rules: É and é are one letter, ß is not SS.
        let e = r.intern("C:\\caf\u{c9}\\x.exe");
        assert_eq!(e, 11);
        assert_eq!(r.intern("c:\\caf\u{e9}\\X.exe"), e);
        assert_ne!(r.intern("C:\\stra\u{df}e.exe"), r.intern("C:\\STRASSE.exe"));
        assert_eq!(r.meta(a).unwrap().name, "b");
        assert_eq!(
            r.take_new()[..2],
            [
                (10, r"C:\A\b.exe".into()),
                (11, "C:\\caf\u{c9}\\x.exe".into())
            ]
        );
        assert!(r.take_new().is_empty());

        r.set_info(a, "Bee\r\n\u{202E}Tool", "  Bee\tCo  ");
        assert_eq!(
            r.meta(a).unwrap(),
            &AppMeta {
                path: r"C:\A\b.exe".into(),
                name: "Bee Tool".into(),
                publisher: "Bee Co".into(),
                ..AppMeta::default()
            }
        );
        r.set_info(a, "\u{202E}\u{200B}", "");
        assert_eq!(r.meta(a).unwrap().name, "b");
        assert_eq!(r.all().len(), 6);
        assert_eq!(r.all()[0], (4, r"C:\Old\app.exe".into()));
    }

    #[test]
    fn who_an_app_is_from() {
        let mut r = Registry::default();
        let id = r.intern(r"C:\A\a.exe");
        let mut facts = Facts {
            company: "Microsoft Corporation".into(),
            ..Facts::default()
        };
        let mut by = |sign, signer: &str| {
            (facts.sign, facts.signer) = (sign, signer.into());
            r.set_facts(id, &facts);
            r.meta(id).unwrap().by().to_string()
        };
        // Not checked: what the file claims. Checked: only what is proven.
        assert_eq!(by(Sign::Unknown, ""), "Microsoft Corporation");
        assert_eq!(by(Sign::Valid, "Good\u{202E} Co"), "Good Co");
        assert_eq!(by(Sign::None, ""), "Unsigned");
        assert_eq!(by(Sign::Bad, "Good Co"), "Unsigned");
        // The file knows less than this run does, apart from when the app was first seen.
        r.saw(id, 500);
        let row = StoredFacts {
            id,
            sign: Sign::Valid,
            signer: "Old".into(),
            first_seen: 7,
            last_seen: 90,
            ..StoredFacts::default()
        };
        r.load_facts(&[row]);
        let m = r.meta(id).unwrap();
        assert_eq!((m.sign, m.first_seen, m.last_seen), (Sign::Bad, 7, 500));
    }

    /// A program with the signature of Windows. `{win}` in the path is the folder of Windows.
    fn own(path: &str) -> AppMeta {
        AppMeta {
            path: path.replace("{win}", windows_dir()),
            sign: Sign::Valid,
            signer: "Microsoft Windows".into(),
            ..AppMeta::default()
        }
    }

    #[test]
    fn programs_of_windows() {
        assert!(!windows_dir().is_empty());
        let is = |meta: &AppMeta| kind(meta, false) == AppKind::Windows;
        for path in [
            r"{win}\explorer.exe",
            r"{win}\System32\svchost.exe",
            r"{win}\SYSTEM32\wbem\WmiPrvSE.exe",
            r"{win}\SysWOW64\dllhost.exe",
            r"{win}\SystemApps\Some.Part_cw5n1h2txyewy\SearchHost.exe",
            r"{win}\ImmersiveControlPanel\SystemSettings.exe",
        ] {
            assert!(is(&own(path)), "{path}");
        }
        let lower = windows_dir().to_lowercase();
        assert!(is(&own(&format!(r"{lower}\system32\lsass.exe"))));
        for name in ["System", "Registry", "Secure System", COMPRESSED] {
            let bare = AppMeta {
                path: name.into(),
                ..AppMeta::default()
            };
            assert!(is(&bare), "{name}");
        }
        // Defender is updated outside of the folder of Windows, by another signer of Windows.
        let mut defender = own(&format!(r"{}\Platform\1\MsMpEng.exe", defender()[0]));
        defender.signer = "Microsoft Windows Publisher".into();
        assert!(is(&defender));
        let mut widgets =
            own(r"C:\Program Files\WindowsApps\W_1_x64__cw5n1h2txyewy\WidgetBoard.exe");
        assert!(!is(&widgets), "nobody has checked that folder");
        widgets.package = "W_cw5n1h2txyewy".into();
        assert!(is(&widgets));
    }

    #[test]
    fn what_only_looks_like_windows_stays_in_sight() {
        let seen = |meta: &AppMeta| kind(meta, false) == AppKind::Background;
        let svchost = own(r"{win}\System32\svchost.exe");
        // Not signed, not checked yet, changed since, or signed by somebody else.
        for sign in [Sign::None, Sign::Unknown, Sign::Bad] {
            let fake = AppMeta {
                sign,
                publisher: "Microsoft Windows".into(),
                ..svchost.clone()
            };
            assert!(seen(&fake), "{sign:?}");
        }
        for signer in [
            "",
            "Skutta Software GmbH",
            "Microsoft Corporation",
            "Microsoft Windows Hardware Compatibility Publisher",
            "Microsoft Windows LLC",
            "microsoft windows",
        ] {
            let fake = AppMeta {
                signer: signer.into(),
                publisher: "Microsoft Corporation".into(),
                ..svchost.clone()
            };
            assert!(seen(&fake), "{signer}");
        }
        // A copy keeps its signature. These are places where users can write, or that nobody knows.
        for path in [
            r"C:\Users\Me\AppData\Local\Temp\svchost.exe",
            r"D:\svchost.exe",
            r"\\server\share\Windows\System32\svchost.exe",
            r"{win}\Temp\svchost.exe",
            r"{win}\Tasks\svchost.exe",
            r"{win}\tracing\svchost.exe",
            r"{win}\Tasks:svchost.exe",
            r"{win}\System32\Tasks\svchost.exe",
            r"{win}\System32\spool\drivers\color\svchost.exe",
            r"{win}\System32\Microsoft\Crypto\RSA\MachineKeys\svchost.exe",
            r"{win}\SysWOW64\Tasks\svchost.exe",
            r"{win}\New Folder\svchost.exe",
            r"{win}Apps\svchost.exe",
            r"{win} \System32\svchost.exe",
            r"{win}\System32\..\..\Users\Me\svchost.exe",
            r"{win}\System32/../../Users/Me/svchost.exe",
            r"\\?\{win}\System32\svchost.exe",
        ] {
            assert!(seen(&own(path)), "{path}");
        }
        // A name without a folder is that of a file whose path could not be read.
        for path in ["svchost.exe", "System.exe", "system", "", "<unknown>"] {
            assert!(seen(&own(path)), "{path}");
        }
        // They run what others have written.
        for file in ["wscript.exe", r"WindowsPowerShell\v1.0\PowerShell.exe"] {
            assert!(seen(&own(&format!(r"{{win}}\System32\{file}"))), "{file}");
        }
    }

    #[test]
    fn a_window_of_its_own_shows_a_program() {
        let app = |path: &str| kind(&own(path), true);
        assert_eq!(app(r"{win}\System32\notepad.exe"), AppKind::App);
        assert_eq!(app(r"{win}\System32\cmd.exe"), AppKind::App);
        let settings = r"{win}\ImmersiveControlPanel\SystemSettings.exe";
        assert_eq!(app(settings), AppKind::App);
        assert_eq!(app(r"C:\Program Files\x\y.exe"), AppKind::App);
        // The desktop and the taskbar have windows that nobody has opened.
        assert_eq!(app(r"{win}\explorer.exe"), AppKind::Windows);
        let mut fake = own(r"{win}\explorer.exe");
        fake.sign = Sign::None;
        assert_eq!(kind(&fake, true), AppKind::App);
    }

    /// The same rule on real files, with the signature as it is read for the lists.
    #[test]
    fn real_files() {
        let of = |path: &str| {
            let facts = crate::facts::read(path);
            AppMeta {
                path: path.into(),
                publisher: facts.company,
                sign: facts.sign,
                signer: facts.signer,
                ..AppMeta::default()
            }
        };
        let real = format!(r"{}\System32\svchost.exe", windows_dir());
        assert_eq!(kind(&of(&real), false), AppKind::Windows);
        let copy = temp_file("svchost.exe", &std::fs::read(&real).unwrap());
        let meta = of(&copy);
        assert_eq!(
            (meta.sign, SIGNERS.contains(&meta.signer.as_str())),
            (Sign::Valid, true)
        );
        assert_eq!(kind(&meta, false), AppKind::Background);
    }

    #[test]
    fn icon_pixels_and_no_leak() {
        let cmd = cmd_exe();
        let px = icon_bgra(&cmd, 20).unwrap();
        assert_eq!(px.len(), 1600);
        assert!(px.chunks_exact(4).any(|p| p[3] == 255));
        assert!(px
            .chunks_exact(4)
            .all(|p| p[..3].iter().all(|&c| c <= p[3])));
        assert_eq!(icon_bgra(&cmd, 0), None);
        assert_eq!(icon_bgra(&cmd, 257), None);
        let plain = temp_file("no-icon.bin", b"nothing");
        assert_eq!(icon_bgra(&plain, 20), None);

        // SAFETY: counters of this process.
        let count = |what| unsafe { GetGuiResources(GetCurrentProcess(), what) } as i64;
        let before = (count(GR_GDIOBJECTS), count(GR_USEROBJECTS));
        for i in 0..500 {
            // Success and failure paths.
            let _ = icon_bgra(if i % 5 == 0 { &plain } else { &cmd }, 20);
        }
        // A leak is at least one object per call. Other tests in this process may hold a few.
        assert!((count(GR_GDIOBJECTS) - before.0).abs() < 50);
        assert!((count(GR_USEROBJECTS) - before.1).abs() < 50);
    }

    #[test]
    fn window_makes_an_app() {
        let make = |title, owner: Option<HWND>| unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                title,
                WS_POPUP | WS_VISIBLE,
                -32000,
                -32000,
                1,
                1,
                owner,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let me = unsafe { GetCurrentProcessId() };
        let titled = make(w!("Task Control test"), None);
        let untitled = make(PCWSTR::null(), None);
        let owned = make(w!("Task Control owned"), Some(titled));
        assert_eq!(window_pid(titled), Some(me));
        assert_eq!(window_pid(untitled), None);
        assert_eq!(window_pid(owned), None);
        assert!(windows_now().contains_key(&me));
        unsafe {
            DestroyWindow(owned).unwrap();
            DestroyWindow(untitled).unwrap();
            DestroyWindow(titled).unwrap();
        }
        assert_eq!(window_pid(titled), None);
    }

    #[test]
    fn names_cannot_disguise() {
        // Right-to-left override: would show as "photoexe.png".
        assert_eq!(stem_name("C:\\x\\photo\u{202E}gnp.exe"), "photognp");
        assert_eq!(clean("a\u{0}b\u{7}c\u{1b}[31m\u{9f}", MAX_NAME), "abc[31m");
        assert_eq!(
            clean("  Good \r\n\t  Name\u{2028}Ltd  ", MAX_NAME),
            "Good Name Ltd"
        );
        assert_eq!(
            clean(
                "s\u{200B}v\u{200D}c\u{2066}h\u{2069}o\u{FEFF}s\u{AD}t\u{E0041}",
                MAX_NAME
            ),
            "svchost"
        );
        assert_eq!(clean("one two three", 7), "one two");
        assert_eq!(clean("\u{3164}\u{2800}\u{202E}", MAX_NAME), "");
        assert_eq!(stem_name("C:\\x\\\u{202E}.exe"), "Unnamed");
        assert_eq!(stem_name(""), "Unnamed");
        assert_eq!(stem_name(".config"), ".config");
        assert_eq!(clean(&"x".repeat(5000), MAX_NAME).chars().count(), MAX_NAME);
        assert_eq!(
            clean(&"\u{e9} ".repeat(5000), MAX_NAME).chars().count(),
            MAX_NAME - 1
        );
        assert_eq!(
            clean("Caf\u{e9} \u{65e5}\u{672c}", MAX_NAME),
            "Caf\u{e9} \u{65e5}\u{672c}"
        );
    }

    #[test]
    fn version_strings_well_formed() {
        let en = vtable("040904B0", "Good Tool", "Good Co");
        let de = vtable("040704b0", "Gutes Werkzeug", "Gut GmbH");
        let good = ("Good Tool".to_string(), "Good Co".to_string());
        assert_eq!(
            version_strings(&vblock(std::slice::from_ref(&en), None)),
            good
        );
        let both = [en, de];
        assert_eq!(version_strings(&vblock(&both, Some([0x409, 0x4B0]))), good);
        // The first translation picks the table, in either letter case.
        assert_eq!(
            version_strings(&vblock(&both, Some([0x407, 0x4B0]))),
            ("Gutes Werkzeug".to_string(), "Gut GmbH".to_string())
        );
        // A translation with no table falls back to the first table.
        assert_eq!(version_strings(&vblock(&both, Some([0x411, 0x4B0]))), good);
        assert_eq!(version_strings(&[]), Default::default());
        // The slack Windows leaves after the block is ignored.
        let mut padded = vblock(&both, None);
        padded.extend([0xAB; 300]);
        assert_eq!(version_strings(&padded), good);
    }

    #[test]
    fn version_strings_hostile_values() {
        let long = "A".repeat(20000);
        let t = vtable("040904B0", "Evil\u{202E}\u{7}\r\nTool\u{200B}", &long);
        let (name, publisher) = version_strings(&vblock(&[t], None));
        assert_eq!(name, "Evil Tool");
        assert_eq!(publisher, "A".repeat(MAX_NAME));

        // A value with no NUL and a value length far past the block stops at the end of its node.
        let mut s = vnode("FileDescription", true, &utf16z("Name")[..8], &[]);
        s[2..4].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let mut b = vblock(&[vnode("040904B0", true, &[], &[s])], None);
        assert_eq!(version_strings(&b).0, "Name");
        b.extend(utf16z("SECRET"));
        assert_eq!(version_strings(&b).0, "Name");

        // Every length field set past the end: still inside the slice.
        let mut lying = vblock(&[vtable("040904B0", "Good Tool", "Good Co")], None);
        for at in 0..lying.len() - 5 {
            if lying[at + 4..at + 6] == [1, 0] || at == 0 {
                lying[at..at + 4].copy_from_slice(&[0xFF; 4]);
            }
        }
        let _ = version_strings(&lying);

        // A child of length 0 ends the walk instead of repeating forever.
        let mut zero = vblock(&[vtable("040904B0", "Good Tool", "Good Co")], None);
        let child = node(&zero, 0, zero.len()).unwrap().kids;
        zero[child..child + 2].copy_from_slice(&[0, 0]);
        assert_eq!(version_strings(&zero), Default::default());
    }

    #[test]
    fn version_strings_survive_damage() {
        let b = vblock(
            &[
                vtable("040904B0", "Good Tool", "Good Co"),
                vtable("040704B0", "Gutes Werkzeug", "Gut GmbH"),
            ],
            Some([0x407, 0x4B0]),
        );
        let check = |b: &[u8]| {
            let (name, publisher) = version_strings(b);
            assert!(name.chars().count() <= MAX_NAME && publisher.chars().count() <= MAX_NAME);
        };
        // Cut anywhere.
        for n in 0..b.len() {
            check(&b[..n]);
        }
        // Any one byte wrong.
        for at in 0..b.len() {
            for v in [0x00, 0x01, 0x7F, 0xFF] {
                let mut m = b.clone();
                m[at] = v;
                check(&m);
            }
        }
        // Noise.
        let mut seed = 0x2545_F491u32;
        for len in 0..600 {
            let noise: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            check(&noise);
        }
    }
}
