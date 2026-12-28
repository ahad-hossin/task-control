//! The page file: what Windows uses now, and what is set for the next start.
//!
//! Only the value `PagingFiles` is ever written. Windows itself makes and deletes the files, when
//! the PC restarts; nothing here touches a page file or restarts anything.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{BOOL, HSTRING, PCWSTR};
use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemTimeOfDayInformation,
};
use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows::Win32::Storage::FileSystem::{
    BusType1394, BusTypeFileBackedVirtual, BusTypeMmc, BusTypeSd, BusTypeUsb, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, QueryDosDeviceW, STORAGE_BUS_TYPE,
};
use windows::Win32::System::Ioctl::{
    StorageDeviceProperty, StorageDeviceSeekPenaltyProperty, IOCTL_STORAGE_QUERY_PROPERTY,
};
use windows::Win32::System::ProcessStatus::{
    EnumPageFilesW, GetPerformanceInfo, ENUM_PAGE_FILE_INFORMATION, PERFORMANCE_INFORMATION,
};
use windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;

use crate::apps::{clean, windows_dir};
use crate::reg::{self, Root::Machine};
use crate::system::disks::{control, open, u32_at, DRIVE_FIXED};
use crate::ui::fmt;

const KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
const DUMPS: &str = r"SYSTEM\CurrentControlSet\Control\CrashControl";
const VALUE: &str = "PagingFiles";
/// Under this name the old value is kept in our settings: see `Kept`.
pub const KEPT: &str = "page_file";

const MB: u64 = 1 << 20;
/// The least that Windows' own window takes, in MB.
pub const LEAST: u64 = 16;
/// What has to stay free on the drive, in MB.
const SPARE: u64 = 1024;

/// A page file that is in use. Sizes in bytes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct File {
    pub path: String,
    pub size: u64,
    pub used: u64,
    /// The most since the start of Windows.
    pub peak: u64,
}

impl File {
    pub fn drive(&self) -> Option<char> {
        drive_of(&self.path)
    }
}

/// Of `C:\...` and of `\??\C:\...`, as a capital letter.
fn drive_of(path: &str) -> Option<char> {
    let path = path.strip_prefix(r"\??\").unwrap_or(path);
    let mut c = path.chars();
    let letter = c.next().filter(char::is_ascii_alphabetic)?;
    (c.next() == Some(':')).then(|| letter.to_ascii_uppercase())
}

/// How large a page file may be. In MB.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    /// Windows chooses it.
    Windows,
    Own {
        min: u64,
        max: u64,
    },
}

/// What the value says.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Set {
    /// Windows chooses drive and size.
    Automatic,
    /// By hand, each drive once. Empty: no page file.
    Own(Vec<(char, Size)>),
    /// Something else, as it is written there.
    Other(Vec<String>),
}

impl Set {
    /// `raw` is as `reg::list` gives it.
    pub fn parse(raw: &[u16]) -> Set {
        if raw.is_empty() {
            return Set::Own(Vec::new());
        }
        let lines: Vec<String> = raw
            .split(|&u| u == 0)
            .map(String::from_utf16_lossy)
            .collect();
        if let [one] = &lines[..] {
            if one.eq_ignore_ascii_case(r"?:\pagefile.sys") {
                return Set::Automatic;
            }
        }
        let mut own: Vec<(char, Size)> = Vec::new();
        for line in &lines {
            match one(line) {
                Some(new) if own.iter().all(|o| o.0 != new.0) => own.push(new),
                _ => return Set::Other(lines),
            }
        }
        own.sort_by_key(|o| o.0);
        Set::Own(own)
    }

    /// The value in the forms that Windows' own window writes, small letters included. `None` for
    /// what is not known here.
    pub fn raw(&self) -> Option<Vec<u16>> {
        let lines: Vec<String> = match self {
            Set::Automatic => vec![r"?:\pagefile.sys".into()],
            Set::Own(all) => all
                .iter()
                .map(|(drive, size)| {
                    let (min, max) = match *size {
                        Size::Windows => (0, 0),
                        Size::Own { min, max } => (min, max),
                    };
                    let drive = drive.to_ascii_lowercase();
                    format!(r"{drive}:\pagefile.sys {min} {max}") // lang: no
                })
                .collect(),
            Set::Other(_) => return None,
        };
        Some(lines.join("\0").encode_utf16().collect())
    }

    /// In words, a line for each page file.
    pub fn words(&self) -> Vec<String> {
        match self {
            Set::Automatic => vec![t!("Windows decides").into()],
            Set::Own(all) if all.is_empty() => vec![t!("No page file").into()],
            Set::Own(all) => all
                .iter()
                .map(|(drive, size)| match *size {
                    Size::Windows => tf!("{drive}: Windows chooses", drive = drive),
                    Size::Own { min, max } if min == max => {
                        format!("{drive}: {} GB", gb(min)) // lang: no
                    }
                    Size::Own { min, max } => {
                        let (min, max) = (gb(min), gb(max));
                        tf!(
                            "{drive}: {min} to {max} GB",
                            drive = drive,
                            min = min,
                            max = max
                        )
                    }
                })
                .collect(),
            Set::Other(lines) => lines.iter().take(8).map(|l| clean(l, 128)).collect(),
        }
    }
}

/// One line for one drive. Without sizes Windows chooses them.
fn one(line: &str) -> Option<(char, Size)> {
    let parts: Vec<&str> = line.split(' ').collect();
    let path = *parts.first()?;
    let drive = drive_of(path).filter(|_| {
        let rest = path.get(1..);
        rest.is_some_and(|r| r.eq_ignore_ascii_case(r":\pagefile.sys"))
    })?;
    let number = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        s.parse::<u32>().ok().filter(|_| digits).map(u64::from)
    };
    let size = match parts[1..] {
        [] => Size::Windows,
        [min, max] => match (number(min)?, number(max)?) {
            (0, 0) => Size::Windows,
            (min, max) if min > 0 && min <= max => Size::Own { min, max },
            _ => return None,
        },
        _ => return None,
    };
    Some((drive, size))
}

/// MB as GB, with as few decimals as give the same number of MB again.
pub fn gb(mb: u64) -> String {
    let v = mb as f64 / 1024.0;
    let all = (0..4).map(|n| fmt::decimal(v, n));
    let same = |s: &String| from_gb(s) == Some(mb);
    all.into_iter().find(same).unwrap_or(fmt::decimal(v, 4))
}

/// What was typed as GB, in MB.
pub fn from_gb(text: &str) -> Option<u64> {
    let v: f64 = text.trim().replace(',', ".").parse().ok()?;
    (0.0..=4_000_000.0)
        .contains(&v)
        .then(|| (v * 1024.0).round() as u64)
}

/// A fixed drive with a letter.
#[derive(Clone, PartialEq, Debug)]
pub struct Drive {
    pub letter: char,
    /// May be empty.
    pub label: String,
    /// `None`: Windows does not say.
    pub ssd: Option<bool>,
    /// Bytes.
    pub free: Option<u64>,
    /// Why no page file can be on it.
    pub refused: Option<String>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct State {
    /// `None`: Windows did not say.
    pub files: Option<Vec<File>>,
    /// Drives on which Windows made a page file at its last start, as it wrote down itself.
    pub made: Vec<char>,
    /// It could not make the one that was set, and made another one for this run.
    pub temporary: bool,
    /// The value as it is, for `change`, and what it says.
    pub raw: Vec<u16>,
    pub set: Set,
    pub drives: Vec<Drive>,
    /// Installed memory in MB. 0 is unknown.
    pub memory: u64,
    /// The drive of Windows.
    pub windows: char,
    /// Windows saves a report after a blue screen, and needs a page file for it.
    pub reports: bool,
    /// When Windows started: see `boot`.
    pub boot: i64,
}

/// Reads everything. A drive that sleeps may wake up and take its time.
pub fn look() -> Result<State, String> {
    let failed = |e: windows::core::Error| tf!("Windows did not answer: {why}", why = e.message());
    let raw = reg::list(Machine, KEY, VALUE).map_err(failed)?;
    let made = reg::texts(Machine, KEY, "ExistingPageFiles").unwrap_or_default();
    let number = |key, name| reg::number(Machine, key, name).ok().flatten();
    let own_file = reg::text(Machine, DUMPS, "DedicatedDumpFile");
    let own_file = own_file.ok().flatten().is_some_and(|f| !f.is_empty());
    Ok(State {
        files: in_use(),
        made: made.iter().filter_map(|p| drive_of(p)).collect(),
        temporary: number(KEY, "TempPageFile").is_some_and(|n| n != 0),
        set: Set::parse(&raw),
        raw,
        drives: drives(),
        memory: memory(),
        windows: drive_of(windows_dir()).unwrap_or('C'),
        reports: number(DUMPS, "CrashDumpEnabled").is_some_and(|n| n != 0) && !own_file,
        boot: boot().ok_or(t!("Windows did not say when it started."))?,
    })
}

/// The page files Windows uses now. `None`: it does not say. Quick, no drive is asked.
pub fn in_use() -> Option<Vec<File>> {
    unsafe extern "system" fn add(
        to: *mut c_void,
        info: *mut ENUM_PAGE_FILE_INFORMATION,
        path: PCWSTR,
    ) -> BOOL {
        // SAFETY: `to` is the list below, and Windows gives both others for this call.
        unsafe {
            let (to, info) = (&mut *to.cast::<Vec<(String, [usize; 3])>>(), &*info);
            let sizes = [info.TotalSize, info.TotalInUse, info.PeakUsage];
            to.push((String::from_utf16_lossy(path.as_wide()), sizes));
        }
        true.into()
    }
    let mut found: Vec<(String, [usize; 3])> = Vec::new();
    let mut info = PERFORMANCE_INFORMATION::default();
    // SAFETY: the list outlives the call, and the size is that of `info`.
    unsafe {
        GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32).ok()?;
        EnumPageFilesW(Some(add), (&raw mut found).cast()).ok()?;
    }
    let bytes = |pages: usize| pages as u64 * info.PageSize as u64;
    let file = |(path, [size, used, peak]): (String, [usize; 3])| File {
        path: path.strip_prefix(r"\??\").unwrap_or(&path).into(),
        size: bytes(size),
        used: bytes(used),
        peak: bytes(peak),
    };
    Some(found.into_iter().map(file).collect())
}

fn memory() -> u64 {
    let mut kb = 0;
    // SAFETY: `kb` outlives the call.
    let known = unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_ok();
    if known {
        kb / 1024
    } else {
        0
    }
}

/// When Windows started, in seconds. The same during one run, also when the clock is set. "Shut
/// down" with fast startup does not end a run, and rightly so: Windows makes no page files then.
fn boot() -> Option<i64> {
    // Start, now, zone, number of the zone, what the start was moved by, time asleep.
    let mut t = [0i64; 6];
    // SAFETY: the pointer and length describe `t`.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemTimeOfDayInformation,
            t.as_mut_ptr().cast(),
            size_of_val(&t) as u32,
            &mut 0,
        )
    };
    status.is_ok().then(|| (t[0] - t[4]) / 10_000_000)
}

fn drives() -> Vec<Drive> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    let letters = ('A'..='Z').enumerate().filter(|(i, _)| mask >> i & 1 != 0);
    letters.filter_map(|(_, letter)| drive(letter)).collect()
}

/// `None`: not a fixed drive.
fn drive(letter: char) -> Option<Drive> {
    let root = HSTRING::from(format!(r"{letter}:\"));
    let mut device = [0u16; 512];
    // SAFETY: the texts and buffers outlive the calls.
    unsafe {
        if GetDriveTypeW(&root) != DRIVE_FIXED {
            return None;
        }
        QueryDosDeviceW(&HSTRING::from(format!("{letter}:")), Some(&mut device));
    }
    // A folder under a letter (`subst`), which is not there yet when Windows starts.
    if String::from_utf16_lossy(&device).starts_with(r"\??\") {
        return None;
    }
    let (mut label, mut system) = ([0u16; 261], [0u16; 261]);
    let (mut flags, mut free) = (0, 0);
    // SAFETY: as above.
    let (read, room) = unsafe {
        let (label, system) = (Some(&mut label[..]), Some(&mut system[..]));
        (
            GetVolumeInformationW(&root, label, None, None, Some(&mut flags), system),
            GetDiskFreeSpaceExW(&root, None, None, Some(&mut free)),
        )
    };
    let text = |b: &[u16]| {
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        clean(&String::from_utf16_lossy(&b[..end]), 64)
    };
    let volume = open(&format!(r"\\.\{letter}:"));
    let ask = |what: i32| {
        let query = [what as u32, 0, 0];
        let answer = control(
            **volume.as_ref().ok()?,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query,
            1024,
        );
        answer.ok()
    };
    let ssd = ask(StorageDeviceSeekPenaltyProperty.0).and_then(|a| Some(*a.get(8)? == 0));
    // `STORAGE_DEVICE_DESCRIPTOR::BusType`.
    let bus = ask(StorageDeviceProperty.0).and_then(|a| u32_at(&a, 28));
    Some(Drive {
        letter,
        label: text(&label),
        ssd,
        free: room.is_ok().then_some(free),
        refused: refusal(read.err().map(|e| e.code().0), &text(&system), flags, bus),
    })
}

fn refusal(error: Option<i32>, system: &str, flags: u32, bus: Option<u32>) -> Option<String> {
    const LOCKED: i32 = 0x8031_0000_u32 as i32;
    const FILE_READ_ONLY_VOLUME: u32 = 0x8_0000;
    let bus = bus.map(|b| STORAGE_BUS_TYPE(b as i32));
    let out = [BusTypeUsb, BusTypeSd, BusTypeMmc, BusType1394];
    Some(match error {
        Some(LOCKED) => t!("Locked by BitLocker. Unlock it first.").into(),
        Some(_) => t!("Cannot be read now.").into(),
        None if !system.eq_ignore_ascii_case("NTFS") => {
            tf!(
                "Not possible: it is formatted as {system}, not NTFS.",
                system = system
            )
        }
        None if flags & FILE_READ_ONLY_VOLUME != 0 => {
            t!("Not possible: it can only be read.").into()
        }
        None if bus.is_some_and(|b| out.contains(&b)) => {
            t!("Not possible: it can be unplugged.").into()
        }
        None if bus == Some(BusTypeFileBackedVirtual) => {
            t!("Not possible: it is a file that Windows opens later.").into()
        }
        None => return None,
    })
}

impl State {
    pub fn drive(&self, letter: char) -> Option<&Drive> {
        self.drives.iter().find(|d| d.letter == letter)
    }

    /// MB that the page files on this drive take now.
    fn taken(&self, letter: char) -> u64 {
        let files = self.files.iter().flatten();
        let on = files.filter(|f| f.drive() == Some(letter));
        on.map(|f| f.size / MB).sum()
    }

    /// MB for a page file on this drive. The present one counts as free.
    pub fn room(&self, letter: char) -> Option<u64> {
        let free = self.drive(letter)?.free? / MB;
        Some((free + self.taken(letter)).saturating_sub(SPARE))
    }

    /// The most for one page file in MB, as in Windows' own window.
    pub fn most(&self) -> u64 {
        (3 * self.memory).max(4096)
    }

    /// Whether this can be set for a drive, or why not. What is set already can stay.
    pub fn check(&self, letter: char, size: Size) -> Result<(), String> {
        if matches!(&self.set, Set::Own(all) if all.contains(&(letter, size))) {
            return Ok(());
        }
        let drive = self.drive(letter).ok_or(t!("This drive is gone."))?;
        if let Some(why) = &drive.refused {
            return Err(why.clone());
        }
        let room = self
            .room(letter)
            .ok_or(t!("How much is free is not known."))?;
        let full = || {
            tf!(
                "There is room for {most} GB at most. 1 GB has to stay free.",
                most = down(room)
            )
        };
        let Size::Own { min, max } = size else {
            return if room < LEAST { Err(full()) } else { Ok(()) };
        };
        if min < LEAST {
            return Err(tf!("The least is {least} GB.", least = gb(LEAST)));
        }
        if max < min {
            return Err(t!("The second number has to be at least as large as the first.").into());
        }
        if max > self.most() {
            return Err(tf!(
                "The most on this PC is {most} GB.",
                most = down(self.most())
            ));
        }
        if max > room {
            return Err(full());
        }
        Ok(())
    }

    /// Everything at once, before it is written.
    pub fn check_all(&self, set: &Set) -> Result<(), String> {
        let Set::Own(all) = set else {
            return Ok(());
        };
        let each = |&(letter, size): &(char, Size)| {
            let checked = self.check(letter, size);
            checked.map_err(|why| format!("{letter}: {why}"))
        };
        all.iter().try_for_each(each)
    }

    /// What is worth knowing about a choice before it is made, a sentence each.
    pub fn hints(&self, set: &Set) -> Vec<String> {
        let mut out = Vec::new();
        let Set::Own(all) = set else {
            return out;
        };
        if all.is_empty() {
            out.push(t!("Without a page file, programs can crash when the memory is full.").into());
        }
        for &(letter, size) in all {
            if self.drive(letter).is_some_and(|d| d.ssd == Some(false)) {
                out.push(tf!(
                    "{drive}: is a hard disk. It is much slower than an SSD, and so is the PC when its memory is full.",
                    drive = letter
                ));
            }
            // Windows starts with an eighth of the memory.
            let little = |room| room < (self.memory / 8).max(LEAST);
            if size == Size::Windows && self.room(letter).is_some_and(little) {
                out.push(tf!(
                    "{drive}: has little free space, so the page file may stay too small.",
                    drive = letter
                ));
            }
        }
        if self.reports && all.iter().all(|a| a.0 != self.windows) {
            out.push(tf!(
                "Without a page file on the Windows drive ({drive}:), Windows may not be able to save a report after a blue screen.",
                drive = self.windows
            ));
        }
        out
    }

    /// What is set is not what is in use. For changes that others made.
    pub fn differs(&self) -> bool {
        let used: Vec<(char, Option<u64>)> = match &self.files {
            Some(files) => {
                let one = |f: &File| Some((f.drive()?, Some(f.size / MB)));
                files.iter().filter_map(one).collect()
            }
            None => self.made.iter().map(|d| (*d, None)).collect(),
        };
        match &self.set {
            Set::Automatic => used.is_empty(),
            Set::Own(all) => {
                let fits = |&(letter, size): &(char, Size)| {
                    used.iter().any(|u| {
                        let right = match (size, u.1) {
                            (Size::Own { min, max }, Some(now)) => (min..=max).contains(&now),
                            _ => true,
                        };
                        u.0 == letter && right
                    })
                };
                used.len() != all.len() || !all.iter().all(fits)
            }
            Set::Other(_) => false,
        }
    }
}

/// GB for a limit: never more than it is.
fn down(mb: u64) -> String {
    match mb {
        10_240.. => gb(mb / 1024 * 1024),
        _ => fmt::decimal((mb * 10 / 1024) as f64 / 10.0, 1),
    }
}

/// The value before a change of ours, and after it. Stays in our settings.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Kept {
    /// `State::boot` at the change.
    boot: i64,
    pub before: Vec<u16>,
    pub after: Vec<u16>,
}

impl Kept {
    /// What to keep when `new` is about to be written.
    pub fn new(old: Option<&Kept>, state: &State, new: &[u16]) -> Kept {
        // A second change before the restart: what counts now is still the one before the first.
        let before = match old.filter(|k| k.waits(state) && k.is_last(state)) {
            Some(k) => k.before.clone(),
            None => state.raw.clone(),
        };
        Kept {
            boot: state.boot,
            before,
            after: new.to_vec(),
        }
    }

    pub fn parse(text: &str) -> Option<Kept> {
        let mut parts = text.split(' ');
        let boot = parts.next()?.parse().ok()?;
        let mut units = || {
            let hex = parts.next()?.strip_prefix('x')?.as_bytes().chunks(4);
            let unit = |c: &[u8]| u16::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok();
            hex.map(unit).collect::<Option<Vec<u16>>>()
        };
        Some(Kept {
            boot,
            before: units()?,
            after: units()?,
        })
    }

    pub fn text(&self) -> String {
        let hex = |v: &[u16]| v.iter().map(|u| format!("{u:04x}")).collect::<String>();
        format!("{} x{} x{}", self.boot, hex(&self.before), hex(&self.after))
    }

    /// Nobody has changed the value since.
    fn is_last(&self, state: &State) -> bool {
        self.after == state.raw
    }

    /// Windows has not started again since.
    fn waits(&self, state: &State) -> bool {
        (self.boot - state.boot).abs() < 5
    }

    /// The change counts only after a restart that is still to come.
    pub fn due(&self, state: &State) -> bool {
        self.is_last(state) && self.waits(state) && self.before != self.after
    }

    /// "As it was before" has something to bring back.
    pub fn can_undo(&self, state: &State) -> bool {
        self.is_last(state) && self.before != self.after
    }
}

/// Writes the value, if it still is `old`, and reads it again.
pub fn change(old: &[u16], new: &[u16]) -> Result<(), String> {
    change_in(KEY, old, new)
}

fn change_in(key: &str, old: &[u16], new: &[u16]) -> Result<(), String> {
    let read = || {
        let now = reg::list(Machine, key, VALUE);
        now.map_err(|e| tf!("The setting cannot be read: {why}", why = e.message()))
    };
    if read()? != old {
        return Err(t!("Something else has changed the setting in the meantime. Nothing was saved: look at it again.").into());
    }
    reg::set_list(Machine, key, VALUE, new).map_err(|e| {
        if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
            t!("Windows did not allow it. Nothing was changed.").to_string()
        } else {
            tf!("Nothing was changed: {why}", why = e.message())
        }
    })?;
    if read()? != new {
        return Err(
            t!("Windows did not keep the new setting. Another program may watch over it.").into(),
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn raw(lines: &str) -> Vec<u16> {
        lines.encode_utf16().collect()
    }

    fn set(lines: &str) -> Set {
        Set::parse(&raw(lines))
    }

    fn own(min: u64, max: u64) -> Size {
        Size::Own { min, max }
    }

    fn drive(letter: char, ssd: Option<bool>, free_gb: u64) -> Drive {
        Drive {
            letter,
            label: String::new(),
            ssd,
            free: Some(free_gb << 30),
            refused: None,
        }
    }

    pub(crate) fn state(lines: &str, files: &[(char, u64)]) -> State {
        let file = |&(d, mb): &(char, u64)| File {
            path: format!(r"{d}:\pagefile.sys"),
            size: mb * MB,
            used: MB,
            peak: 2 * MB,
        };
        State {
            files: Some(files.iter().map(file).collect()),
            made: files.iter().map(|f| f.0).collect(),
            temporary: false,
            raw: raw(lines),
            set: set(lines),
            drives: vec![
                drive('C', Some(true), 15),
                drive('D', Some(false), 900),
                drive('H', None, 2),
            ],
            memory: 32 * 1024,
            windows: 'C',
            reports: true,
            boot: 1_000_000,
        }
    }

    #[test]
    fn every_known_form_both_ways() {
        for (text, want) in [
            (r"?:\pagefile.sys", Set::Automatic),
            ("", Set::Own(Vec::new())),
            (r"c:\pagefile.sys 0 0", Set::Own(vec![('C', Size::Windows)])),
            (
                r"h:\pagefile.sys 5120 61440",
                Set::Own(vec![('H', own(5120, 61440))]),
            ),
            (
                "c:\\pagefile.sys 0 0\0h:\\pagefile.sys 16 16",
                Set::Own(vec![('C', Size::Windows), ('H', own(16, 16))]),
            ),
        ] {
            assert_eq!(set(text), want, "{text}");
            assert_eq!(want.raw(), Some(raw(text)), "{text}");
        }
        // Read too, but written in the forms above.
        assert_eq!(set(r"?:\PageFile.sys"), Set::Automatic);
        assert_eq!(set(r"C:\pagefile.sys"), set(r"c:\pagefile.sys 0 0"));
        let turned = set("H:\\PAGEFILE.SYS 1 2\0C:\\pagefile.sys 0 0");
        assert_eq!(
            turned,
            Set::Own(vec![('C', Size::Windows), ('H', own(1, 2))])
        );
    }

    #[test]
    fn unknown_forms_are_shown_and_never_written() {
        let long = "x".repeat(100_000);
        let many = vec![r"c:\pagefile.sys 0 0"; 5000].join("\0");
        for text in [
            r"d:\other\pagefile.sys 16 32",
            r"d:\swap.sys 16 32",
            r"?:\pagefile.sys 16 32",
            "?:\\pagefile.sys\0c:\\pagefile.sys 0 0",
            "c:\\pagefile.sys 0 0\0C:\\pagefile.sys 16 32",
            "c:\\pagefile.sys 0 0\0\0d:\\pagefile.sys 0 0",
            r"c:\pagefile.sys 16",
            r"c:\pagefile.sys 16 32 64",
            r"c:\pagefile.sys 32 16",
            r"c:\pagefile.sys 0 16",
            r"c:\pagefile.sys -1 16",
            r"c:\pagefile.sys +1 16",
            r"c:\pagefile.sys 0x10 0x20",
            r"c:\pagefile.sys 16 99999999999999999999",
            r"c:\pagefile.sys  16 32",
            r"\??\c:\pagefile.sys 0 0",
            r"ä:\pagefile.sys 0 0",
            " ",
            "\u{202E}\u{7}",
            &long,
            &many,
        ] {
            let found = set(text);
            assert!(matches!(found, Set::Other(_)), "{found:?}");
            assert_eq!(found.raw(), None);
            let words = found.words();
            assert!(words.len() <= 8 && words.iter().all(|w| w.chars().count() <= 129));
            assert!(!words.concat().contains(['\u{202E}', '\u{7}', '\0']));
        }
        // Half of a pair of UTF-16.
        assert!(matches!(Set::parse(&[0xD800]), Set::Other(_)));
    }

    #[test]
    fn gigabytes() {
        for (mb, text) in [(5120, "5"), (16, "0.016"), (1536, "1.5"), (800, "0.781")] {
            assert_eq!(gb(mb), text);
        }
        assert!((1..70_000).all(|mb| from_gb(&gb(mb)) == Some(mb)));
        assert_eq!(from_gb(" 1,5 "), Some(1536));
        for bad in ["", ".", "x", "-1", "NaN", "inf", "1e300", "1.5.5"] {
            assert_eq!(from_gb(bad), None, "{bad}");
        }
    }

    #[test]
    fn limits() {
        let s = state(r"h:\pagefile.sys 5120 61440", &[('H', 5120)]);
        assert_eq!(s.most(), 96 * 1024);
        assert_eq!(s.check('C', own(16, 14 * 1024)), Ok(()));
        for (letter, size, part) in [
            ('C', own(15, 1024), "least"),
            ('C', own(1024, 1023), "second"),
            ('C', own(16, 14 * 1024 + 1), "room for 14 GB"),
            ('D', own(16, 96 * 1024 + 1), "most on this PC is 96 GB"),
            ('X', Size::Windows, "gone"),
        ] {
            let why = s.check(letter, size).unwrap_err();
            assert!(why.contains(part), "{why}");
        }
        // Its present page file of 5 GB counts as free: 2 + 5 - 1.
        assert_eq!(s.check('H', own(16, 6 * 1024)), Ok(()));
        assert!(s.check('H', own(16, 6 * 1024 + 1)).is_err());
        // What is set can stay, though there would be no room for it.
        assert_eq!(s.check('H', own(5120, 61440)), Ok(()));
        let both = Set::Own(vec![('C', own(1, 2)), ('H', own(5120, 61440))]);
        assert!(s.check_all(&both).unwrap_err().starts_with("C: "));
        assert_eq!(s.check_all(&Set::Automatic), Ok(()));

        let mut s = s;
        s.memory = 0;
        assert_eq!(s.most(), 4096);
        s.drives[0].free = Some(MB);
        assert!(s.check('C', Size::Windows).is_err());
        s.drives[0].free = None;
        assert!(s.check('C', Size::Windows).is_err());
        s.drives[1].refused = Some("Not possible.".into());
        assert_eq!(s.check('D', Size::Windows), Err("Not possible.".into()));
    }

    #[test]
    fn drives_that_are_refused() {
        let usb = Some(BusTypeUsb.0 as u32);
        assert_eq!(refusal(None, "NTFS", 0, None), None);
        assert_eq!(refusal(None, "NTFS", 0, Some(17)), None);
        for (error, system, flags, bus, part) in [
            (Some(0x8031_0000_u32 as i32), "", 0, None, "BitLocker"),
            (Some(5), "", 0, None, "read now"),
            (None, "FAT32", 0, None, "FAT32"),
            (None, "NTFS", 0x8_0000, None, "only be read"),
            (None, "NTFS", 0, usb, "unplugged"),
        ] {
            let why = refusal(error, system, flags, bus).unwrap();
            assert!(why.contains(part), "{why}");
        }
    }

    #[test]
    fn hints_only_where_they_apply() {
        let mut s = state("", &[]);
        assert!(s.hints(&Set::Automatic).is_empty());
        assert!(s.hints(&set(r"c:\pagefile.sys 0 0")).is_empty());
        let none = s.hints(&set(""));
        assert!(none[0].contains("crash") && none[1].contains("blue screen"));
        let disk = s.hints(&set(r"d:\pagefile.sys 16 16"));
        assert!(disk[0].contains("hard disk") && disk[1].contains("(C:)"));
        assert!(s.hints(&set(r"h:\pagefile.sys 0 0"))[0].contains("little free"));
        s.reports = false;
        assert_eq!(s.hints(&set("")).len(), 1);
    }

    #[test]
    fn what_is_set_and_what_is_used() {
        for (lines, files, differs) in [
            (r"?:\pagefile.sys", &[('D', 4096)][..], false),
            (r"?:\pagefile.sys", &[], true),
            ("", &[], false),
            ("", &[('C', 4096)], true),
            (r"h:\pagefile.sys 5120 61440", &[('H', 5120)], false),
            (r"h:\pagefile.sys 5120 61440", &[('H', 61440)], false),
            (r"h:\pagefile.sys 5120 61440", &[('H', 4096)], true),
            (r"h:\pagefile.sys 5120 61440", &[('C', 5120)], true),
            (r"c:\pagefile.sys 0 0", &[('C', 7)], false),
            (r"c:\pagefile.sys 0 0", &[('C', 7), ('D', 7)], true),
            (r"c:\swap.sys 0 0", &[], false),
        ] {
            assert_eq!(state(lines, files).differs(), differs, "{lines} {files:?}");
        }
        // Without sizes, what Windows wrote down at its start has to do.
        let mut s = state(r"h:\pagefile.sys 5120 61440", &[('H', 1)]);
        s.files = None;
        assert!(!s.differs());
    }

    #[test]
    fn as_it_was_before() {
        let (a, b) = (r"h:\pagefile.sys 5120 61440", r"?:\pagefile.sys");
        let first = Kept::new(None, &state(a, &[]), &raw(b));
        assert_eq!(Kept::parse(&first.text()), Some(first.clone()));
        let mut now = state(b, &[]);
        assert!(first.due(&now) && first.can_undo(&now));
        assert_eq!(first.before, raw(a));

        // A second change before the restart: what counts now is still the first.
        let second = Kept::new(Some(&first), &now, &raw(""));
        assert_eq!(second.before, raw(a));
        // Taken back: nothing is left to do.
        let back = Kept::new(Some(&first), &now, &raw(a));
        assert!(!back.due(&state(a, &[])) && !back.can_undo(&state(a, &[])));

        now.boot += 5000;
        assert!(!first.due(&now) && first.can_undo(&now));
        // A change after the restart starts from what counted then.
        assert_eq!(Kept::new(Some(&first), &now, &raw("")).before, raw(b));
        // Somebody else has changed it.
        let other = state("", &[]);
        assert!(!first.due(&other) && !first.can_undo(&other));

        let empty = Kept::new(None, &state("", &[]), &[]);
        assert_eq!(Kept::parse(&empty.text()), Some(empty));
        for bad in [
            "",
            "1",
            "1 x x zz",
            "x x x",
            "1 xzzzz x",
            "1 0041 x",
            "1 x\u{e4}\u{e4} x",
        ] {
            let kept = Kept::parse(bad);
            assert!(kept.is_none() || bad == "1 x x zz", "{bad}");
        }
    }

    #[test]
    fn reads_this_pc() {
        let s = look().unwrap();
        println!("{s:#?}");
        assert!(s.drive(s.windows).is_some());
        let files = s.files.as_ref().unwrap();
        for f in files {
            assert!(
                f.used <= f.size && f.used <= f.peak && f.peak <= f.size,
                "{f:?}"
            );
            assert!(f.drive().is_some());
        }
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert_eq!(boot(), Some(s.boot));
    }

    /// Never the real value: a key that only this test knows, gone at the restart at the latest.
    #[test]
    #[ignore = "needs administrator rights"]
    fn admin_change_is_written_and_compared() {
        let key = format!(r"SOFTWARE\Task Control Test {}", std::process::id());
        assert!(reg::create(Machine, &key, true).unwrap());
        let written = std::panic::catch_unwind(|| {
            let mut old = Vec::new();
            for text in [
                r"?:\pagefile.sys",
                r"h:\pagefile.sys 5120 61440",
                "c:\\pagefile.sys 0 0\0d:\\pagefile.sys 16 32",
                r"d:\other\swap.sys 1 2 3",
                "",
            ] {
                change_in(&key, &old, &raw(text)).unwrap();
                assert_eq!(reg::list(Machine, &key, VALUE).unwrap(), raw(text));
                // Changed by somebody else in the meantime.
                if !text.is_empty() {
                    assert!(change_in(&key, &raw("else"), &[]).is_err());
                }
                assert_eq!(reg::list(Machine, &key, VALUE).unwrap(), raw(text));
                old = raw(text);
            }
            assert_eq!(reg::values(Machine, &key).unwrap(), [VALUE]);
            // Of another kind: not ours to change.
            reg::set_text(Machine, &key, VALUE, "text").unwrap();
            assert!(change_in(&key, &[], &raw("x")).is_err());
            assert_eq!(reg::text(Machine, &key, VALUE).unwrap().unwrap(), "text");
        });
        reg::delete_key(Machine, &key).unwrap();
        written.unwrap();
    }
}
