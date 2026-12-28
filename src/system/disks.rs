//! Health of the drives and free space of the volumes. S6.
//!
//! Only questions are asked, with handles that may neither read nor write, so no administrator
//! rights are needed and nothing on a drive can change. A drive that sleeps is not asked, and each
//! one is asked on a thread of its own, because a broken one may never answer.

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, Row};
use windows::core::{Owned, BOOL, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Registry_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
    CM_Get_Device_Interface_ListW, CM_Get_Parent, CM_Locate_DevNodeW, CM_DRP_SERVICE,
    CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
    CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
use windows::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeNvme, BusTypeRAID, BusTypeSas, BusTypeSata, BusTypeScsi, CreateFileW,
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetVolumeInformationW, GetVolumePathNamesForVolumeNameW, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, STORAGE_BUS_TYPE,
};
use windows::Win32::Storage::Nvme::NVME_HEALTH_INFO_LOG;
use windows::Win32::System::Ioctl::{
    NVMeDataTypeLogPage, ProtocolTypeNvme, StorageDeviceEnduranceProperty, StorageDeviceProperty,
    StorageDeviceProtocolSpecificProperty, DISK_EXTENT, GUID_DEVINTERFACE_DISK,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_PREDICT_FAILURE, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, VOLUME_DISK_EXTENTS,
};
use windows::Win32::System::Power::GetDevicePowerState;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::alerts;
use crate::apps::clean;
use crate::db::device_id;
use crate::events::{self, Event, Kind, Who};
use crate::lang;
use crate::recorder::{Notice, Reply, Shared, DEV_DISK, DEV_VOLUME};
use crate::sample::disk::{identity, unique};
use crate::update;

// Bits of `Health::state`.
pub const FAIL_PREDICTED: u32 = 1;
pub const SPARE_LOW: u32 = 2;
pub const UNRELIABLE: u32 = 4;
pub const READ_ONLY: u32 = 8;
pub const BACKUP_FAILED: u32 = 16;

const DAY: i64 = 86_400;
/// The first look, and the time between two.
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(3600);
/// How long one drive or volume may take.
const LIMIT: Duration = Duration::from_secs(20);
/// As in `sample::disk`.
const MAX_DRIVES: u32 = 32;
/// `disk_health.state` of a drive whose health is not known.
const STATE_UNKNOWN: i64 = -1;
pub(super) const DRIVE_FIXED: u32 = 3;
/// Missing in the crate.
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x56_0000;

/// `None` is what the drive does not say.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Health {
    pub state: u32,
    /// False when nothing is known: the drive says nothing at all, or it cannot be told from another
    /// one with the same serial number.
    pub known: bool,
    pub temp_c: Option<i32>,
    /// Percent used up.
    pub wear: Option<u32>,
    pub spare: Option<u32>,
    pub hours: Option<u64>,
    /// Bytes.
    pub written: Option<u64>,
    pub errors: Option<u64>,
}

/// The newest stored health of a drive. A volume has only its key and name.
#[derive(Clone, PartialEq, Debug)]
pub struct Stored {
    /// `recorder::DEV_DISK` or `DEV_VOLUME`.
    pub kind: u8,
    pub key: String,
    pub name: String,
    pub t: i64,
    pub health: Health,
}

pub(super) fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let bytes = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// From the answer to the question for the health log of an NVMe drive.
fn decode_nvme(answer: &[u8]) -> Option<Health> {
    // A STORAGE_PROTOCOL_DATA_DESCRIPTOR: version and size, then the STORAGE_PROTOCOL_SPECIFIC_DATA,
    // from whose start the offset of the log counts.
    let (at, len) = (u32_at(answer, 24)? as usize, u32_at(answer, 28)? as usize);
    let start = at.checked_add(8)?;
    let log = answer.get(start..start.checked_add(512)?)?;
    let warning = log[offset_of!(NVME_HEALTH_INFO_LOG, CriticalWarning)];
    // All bytes the same, or bits that no drive may set: not a health log.
    if len < 512 || log.iter().all(|b| *b == log[0]) || warning & 0xC0 != 0 {
        return None;
    }
    // 128-bit numbers. One that the database cannot hold is nonsense.
    let number = |off: usize| {
        let n = u128::from_le_bytes(log[off..off + 16].try_into().ok()?);
        i64::try_from(n).ok().map(|n| n as u64)
    };
    let state = [
        (0, SPARE_LOW),
        (2, UNRELIABLE),
        (3, READ_ONLY),
        (4, BACKUP_FAILED),
    ]
    .iter()
    .filter(|(bit, _)| warning & 1 << bit != 0)
    .fold(0, |all, (_, state)| all | state);
    let t = offset_of!(NVME_HEALTH_INFO_LOG, Temperature);
    let kelvin = i32::from(u16::from_le_bytes([log[t], log[t + 1]]));
    let spare = u32::from(log[offset_of!(NVME_HEALTH_INFO_LOG, AvailableSpare)]);
    Some(Health {
        state,
        known: true,
        temp_c: Some(kelvin - 273).filter(|c| (-40..=150).contains(c)),
        wear: Some(log[offset_of!(NVME_HEALTH_INFO_LOG, PercentageUsed)].into()),
        spare: Some(spare).filter(|s| *s <= 100),
        hours: number(offset_of!(NVME_HEALTH_INFO_LOG, PowerOnHours)),
        // In units of 1000 sectors of 512 bytes.
        written: number(offset_of!(NVME_HEALTH_INFO_LOG, DataUnitWritten))
            .and_then(|n| n.checked_mul(512_000))
            .filter(|n| i64::try_from(*n).is_ok()),
        // Not the number of log entries: harmless commands raise that one.
        errors: number(offset_of!(NVME_HEALTH_INFO_LOG, MediaErrors)),
    })
}

/// From a STORAGE_PREDICT_FAILURE: the drive's own verdict, and for ATA drives the SMART table, which
/// Windows passes on there. `wear` is not in it.
fn decode_smart(answer: &[u8]) -> Option<Health> {
    let mut h = Health {
        state: if u32_at(answer, 0)? != 0 {
            FAIL_PREDICTED
        } else {
            0
        },
        known: true,
        ..Default::default()
    };
    let Some(table) = answer.get(4..516) else {
        return Some(h);
    };
    if table.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)) != 0 {
        return Some(h); // the checksum is wrong, so it is something else
    }
    // 30 entries of 12 bytes: number, two bytes of flags, value, worst, raw value.
    let raw = |id: u8| {
        let entry = table[2..362].chunks_exact(12).find(|e| e[0] == id)?;
        u32_at(entry, 5)
    };
    // Newer drives use the upper bytes for the lowest and highest so far. Some have 190 only.
    let temp = raw(194).or(raw(190)).map(|v| (v & 0xFF) as i32);
    h.temp_c = temp.filter(|c| (1..=150).contains(c));
    h.hours = raw(9).map(u64::from);
    // Moved sectors, unreadable data, sectors waiting to be moved, sectors that cannot be.
    let errors = [5, 187, 197, 198].into_iter().filter_map(raw);
    h.errors = errors.map(u64::from).reduce(|a, b| a + b);
    Some(h)
}

/// Percent used up, from a STORAGE_ENDURANCE_DATA_DESCRIPTOR.
fn decode_wear(answer: &[u8]) -> Option<u32> {
    const LIFE: u32 = 1 << 2;
    (u32_at(answer, 8)? & LIFE != 0)
        .then(|| u32_at(answer, 20))?
        .filter(|w| *w <= 255)
}

/// Opens a drive or volume without the right to read or write.
pub(super) fn open(path: &str) -> windows::core::Result<Owned<HANDLE>> {
    // SAFETY: the path outlives the call; the handle is new and has no other owner.
    unsafe {
        let handle = CreateFileW(
            &HSTRING::from(path),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )?;
        Ok(Owned::new(handle))
    }
}

fn open_drive(index: u32) -> windows::core::Result<Owned<HANDLE>> {
    open(&format!(r"\\.\PhysicalDrive{index}"))
}

pub(super) fn control(
    h: HANDLE,
    code: u32,
    input: &[u32],
    size: usize,
) -> windows::core::Result<Vec<u8>> {
    let mut out = vec![0u8; size];
    let mut len = 0;
    // SAFETY: the pointers and lengths describe `input` and `out`.
    unsafe {
        DeviceIoControl(
            h,
            code,
            Some(input.as_ptr().cast()),
            size_of_val(input) as u32,
            Some(out.as_mut_ptr().cast()),
            size as u32,
            Some(&mut len),
            None,
        )?;
    }
    out.truncate(len as usize);
    Ok(out)
}

/// `None`: Windows cannot say.
///
/// shortcut: a drive that another program put to sleep behind Windows' back counts as awake. If one
/// turns up, ask it with the ATA command CHECK POWER MODE, which needs administrator rights.
fn awake(h: HANDLE) -> Option<bool> {
    let mut on = BOOL(0);
    // SAFETY: `on` outlives the call, which asks Windows and not the drive.
    unsafe { GetDevicePowerState(h, &mut on) }
        .as_bool()
        .then_some(on.as_bool())
}

/// Key as `identity` gives it, and name. Windows knows them, so the drive is not touched.
fn who(h: HANDLE, index: u32) -> (String, String, Vec<u8>) {
    let query = [StorageDeviceProperty.0 as u32, 0, 0];
    let d = control(h, IOCTL_STORAGE_QUERY_PROPERTY, &query, 1024).unwrap_or_default();
    let (key, name) = identity(&d, index);
    (key, name, d)
}

/// Whether a drive may be asked for its temperature and health, by the driver of its controller
/// as `driver` gives it. Those questions go straight to that driver, and some of other makers
/// (RAID, the makers' own NVMe ones) hang or crash Windows on them. So only Windows' own two are
/// asked, and a driver that is not known counts as another maker's.
pub fn may_ask(driver: Option<&str>) -> bool {
    driver.is_some_and(|d| {
        ["stornvme", "storahci"]
            .iter()
            .any(|own| d.eq_ignore_ascii_case(own))
    })
}

/// The lists of the Configuration Manager: strings that end with 0, and one more 0 at the end.
fn strings(buf: &[u16]) -> impl Iterator<Item = &[u16]> {
    buf.split(|&c| c == 0).filter(|s| !s.is_empty())
}

/// The driver of the controller of drive number `index`: the service of the device above the drive
/// in the device tree. A USB drive has the driver of its case there, and a storage space
/// `spaceport`. `None`: not found. Windows answers from its device list, so no drive is touched.
pub fn driver(index: u32) -> Option<String> {
    /// Of the class "Disk drives".
    const DRIVES: &str = "{4d36e967-e325-11ce-bfc1-08002be10318}";
    const FILE_DEVICE_DISK: u32 = 7;
    let (class, flags) = (
        HSTRING::from(DRIVES),
        CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT,
    );
    let mut len = 0;
    // SAFETY: the buffer is passed with its length.
    let ids = unsafe {
        if CM_Get_Device_ID_List_SizeW(&mut len, &class, flags) != CR_SUCCESS {
            return None;
        }
        let mut ids = vec![0u16; len as usize];
        (CM_Get_Device_ID_ListW(&class, &mut ids, flags) == CR_SUCCESS).then_some(ids)?
    };
    let number = |id: &[u16]| {
        // One path is some 100 characters; a longer list than this is not a drive's.
        let (mut paths, id) = ([0u16; 1024], HSTRING::from_wide(id));
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        // SAFETY: as above.
        let found = unsafe {
            CM_Get_Device_Interface_ListW(&GUID_DEVINTERFACE_DISK, &id, &mut paths, flags)
        };
        let path = strings(&paths).next().filter(|_| found == CR_SUCCESS)?;
        let h = open(&String::from_utf16_lossy(path)).ok()?;
        let n = control(
            *h,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            &[],
            size_of::<STORAGE_DEVICE_NUMBER>(),
        );
        let n = n.ok()?;
        (u32_at(&n, 0)? == FILE_DEVICE_DISK).then_some(u32_at(&n, 4)?)
    };
    let id = strings(&ids).find(|id| number(id) == Some(index))?;
    let (mut drive, mut above, mut name, mut bytes) = (0, 0, [0u16; 256], 512);
    // SAFETY: `id` is copied with a 0 at its end; `name` is passed with its length in bytes.
    unsafe {
        let id = HSTRING::from_wide(id);
        let found = CM_Locate_DevNodeW(&mut drive, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL);
        if found != CR_SUCCESS || CM_Get_Parent(&mut above, drive, 0) != CR_SUCCESS {
            return None;
        }
        let name = Some(name.as_mut_ptr().cast());
        let got =
            CM_Get_DevNode_Registry_PropertyW(above, CM_DRP_SERVICE, None, name, &mut bytes, 0);
        (got == CR_SUCCESS).then_some(())?;
    }
    let name = String::from_utf16_lossy(strings(&name).next()?);
    Some(name)
}

/// Asks a drive that is awake, if `driver` is one that `may_ask` allows.
fn ask_health(h: HANDLE, bus: STORAGE_BUS_TYPE, driver: Option<&str>) -> Health {
    if !may_ask(driver) {
        return Health::default();
    }
    // Not USB and the like: there is no telling whether the drive in the case is asleep, and the
    // answers are the case's own inventions as often as not.
    let asked = [
        BusTypeNvme,
        BusTypeSata,
        BusTypeAta,
        BusTypeRAID,
        BusTypeSas,
        BusTypeScsi,
    ];
    if !asked.contains(&bus) {
        return Health::default();
    }
    const HEALTH_LOG: u32 = 2;
    let query = [
        StorageDeviceProtocolSpecificProperty.0 as u32,
        0,
        ProtocolTypeNvme.0 as u32,
        NVMeDataTypeLogPage.0 as u32,
        HEALTH_LOG,
        0,
        40, // offset and length of the log
        512,
        0,
        0,
        0,
        0,
    ];
    let nvme = control(h, IOCTL_STORAGE_QUERY_PROPERTY, &query, 8 + 40 + 512);
    if let Some(health) = nvme.ok().and_then(|b| decode_nvme(&b)) {
        return health;
    }
    let smart = control(h, IOCTL_STORAGE_PREDICT_FAILURE, &[], 516);
    let Some(mut health) = smart.ok().and_then(|b| decode_smart(&b)) else {
        return Health::default();
    };
    let query = [StorageDeviceEnduranceProperty.0 as u32, 0, 0];
    let wear = control(h, IOCTL_STORAGE_QUERY_PROPERTY, &query, 256);
    health.wear = wear.ok().and_then(|b| decode_wear(&b));
    health
}

struct Look {
    index: u32,
    /// As `identity` gives it: two drives can have the same.
    key: String,
    name: String,
    /// `None`: asleep.
    health: Option<Health>,
}

fn look(index: u32) -> windows::core::Result<Option<Look>> {
    let h = match open_drive(index) {
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(None),
        other => other?,
    };
    let (key, name, d) = who(*h, index);
    let bus = u32_at(&d, offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType)).unwrap_or(0);
    let health = (awake(*h) == Some(true))
        .then(|| ask_health(*h, STORAGE_BUS_TYPE(bus as i32), driver(index).as_deref()));
    Ok(Some(Look {
        index,
        key,
        name,
        health,
    }))
}

/// Key, name and health of drive number `index`. `None`: no such drive, or it is asleep. The key is
/// the one of the device list if the drives were there in the order of their numbers.
pub fn read(index: u32) -> windows::core::Result<Option<(String, String, Health)>> {
    let Some(d) = look(index)? else {
        return Ok(None);
    };
    let mut all: Vec<Look> = (0..MAX_DRIVES)
        .filter(|i| *i != index)
        .filter_map(|index| {
            let (key, name, _) = who(*open_drive(index).ok()?, index);
            Some(Look {
                index,
                key,
                name,
                health: None,
            })
        })
        .collect();
    all.push(d);
    all.sort_by_key(|d| d.index);
    let d = tell_apart(all).into_iter().find(|d| d.index == index);
    Ok(d.and_then(|d| Some((d.key, d.name, d.health?))))
}

/// Makes the health of drives unknown that cannot be told apart, and gives all of them the keys of
/// the device list. Which of the two Windows lists first can change, so any health could be the
/// other one's.
fn tell_apart(mut drives: Vec<Look>) -> Vec<Look> {
    let base = |d: &Look| {
        let end = format!("|#{}", d.index);
        d.key
            .strip_suffix(end.as_str())
            .unwrap_or(&d.key)
            .to_string()
    };
    let bases: Vec<String> = drives.iter().map(base).collect();
    let mut taken: Vec<String> = Vec::new();
    for (d, b) in drives.iter_mut().zip(&bases) {
        if bases.iter().filter(|other| *other == b).count() > 1 {
            d.health = d.health.take().map(|_| Health::default());
        }
        d.key = unique(d.key.clone(), d.index, taken.iter().map(String::as_str));
        taken.push(d.key.clone());
    }
    drives
}

struct Space {
    key: String,
    name: String,
    free: u64,
    total: u64,
}

/// The GUID paths of all volumes.
fn volumes() -> Vec<String> {
    let text = |b: &[u16; 64]| {
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        String::from_utf16_lossy(&b[..end])
    };
    let mut buf = [0u16; 64];
    let mut out = Vec::new();
    // SAFETY: the calls get the length of the buffer, and the handle is closed after its last use.
    unsafe {
        let Ok(find) = FindFirstVolumeW(&mut buf) else {
            return out;
        };
        loop {
            out.push(text(&buf));
            if FindNextVolumeW(find, &mut buf).is_err() {
                break;
            }
        }
        let _ = FindVolumeClose(find);
    }
    out
}

/// `None`: not a fixed volume with a letter or folder, or it is asleep, locked or gone.
fn space_of(volume: &str) -> Option<Space> {
    let path = HSTRING::from(volume);
    // The numbers of its drives. Without the last backslash it is the volume and not its root folder.
    let h = open(volume.trim_end_matches('\\')).ok()?;
    let size = size_of::<VOLUME_DISK_EXTENTS>() + 31 * size_of::<DISK_EXTENT>();
    let on = control(*h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], size).unwrap_or_default();
    let first = offset_of!(VOLUME_DISK_EXTENTS, Extents);
    for i in 0..u32_at(&on, 0).unwrap_or(0) as usize {
        let disk = u32_at(&on, first + i * size_of::<DISK_EXTENT>())?;
        if open_drive(disk).is_ok_and(|d| awake(*d) == Some(false)) {
            return None;
        }
    }
    let (mut names, mut label) = ([0u16; 1024], [0u16; 261]);
    let (mut total, mut free) = (0, 0);
    // SAFETY: the path and the buffers outlive the calls.
    unsafe {
        if GetDriveTypeW(&path) != DRIVE_FIXED {
            return None;
        }
        GetVolumePathNamesForVolumeNameW(&path, Some(&mut names), &mut 0).ok()?;
        GetDiskFreeSpaceExW(&path, None, Some(&mut total), Some(&mut free)).ok()?;
        let _ = GetVolumeInformationW(&path, Some(&mut label), None, None, None, None);
    }
    let text = |b: &[u16]| {
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        String::from_utf16_lossy(&b[..end])
    };
    let place = text(&names);
    let place = place.trim_end_matches('\\');
    if place.is_empty() || total == 0 {
        return None; // such as the volume Windows starts from, which nobody can use
    }
    Some(Space {
        key: volume.into(),
        name: clean(&format!("{place} {}", text(&label)), 128),
        free,
        total,
    })
}

/// Runs questions that may never be answered, each on a thread of its own.
struct Helpers<T>(HashMap<String, Receiver<T>>);

impl<T: Send + 'static> Helpers<T> {
    /// `None` after `limit`. Then nothing is asked under this name until that thread has come back.
    fn ask(
        &mut self,
        name: &str,
        limit: Duration,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        if let Some(old) = self.0.get(name) {
            if matches!(old.try_recv(), Err(TryRecvError::Empty)) {
                return None;
            }
            self.0.remove(name);
        }
        let (tx, rx) = channel();
        let run = move || {
            let _ = tx.send(job());
        };
        std::thread::Builder::new()
            .name("disk".into())
            .spawn(run)
            .ok()?;
        match rx.recv_timeout(limit) {
            Ok(answer) => Some(answer),
            Err(RecvTimeoutError::Timeout) => {
                self.0.insert(name.into(), rx);
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

/// Starts a thread that ends with the process. It stores health and free space once an hour, unless
/// recording is paused. After that it looks for updates, which can hold up the next look at the
/// disks for 2 minutes.
pub fn watch(shared: Arc<Shared>) {
    let run = move || {
        // SAFETY: plain call on the current thread. Failing leaves the priority as it is.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        let mut drives = Helpers(HashMap::new());
        let mut spaces = Helpers(HashMap::new());
        let mut unstored = HashMap::new();
        let mut look_at_disks = || {
            let found = (0..MAX_DRIVES).filter_map(|i| {
                let answer = drives.ask(&i.to_string(), LIMIT, move || look(i));
                answer?.ok()?
            });
            let found = tell_apart(found.collect());
            let space = volumes().into_iter().filter_map(|v| {
                let name = v.clone();
                spaces.ask(&name, LIMIT, move || space_of(&v))?
            });
            let space = space.collect();
            keep(&shared, found, space, &mut unstored);
        };
        let mut due = Instant::now() + FIRST;
        let left = |due: Instant| due.saturating_duration_since(Instant::now());
        while let Some(early) = shared.wait_look(left(due)) {
            if !early {
                if !shared.paused.load(Relaxed) {
                    look_at_disks();
                }
                due = Instant::now() + EVERY;
            }
            update::daily(&shared);
        }
    };
    let _ = std::thread::Builder::new().name("disks".into()).spawn(run);
}

/// The drives with a warning: key, name and text.
type Warnings = Vec<(String, String, Text)>;
/// In English for the history, and in the language of the user.
type Text = [String; 2];
type Rows = Vec<(i64, Health)>;

/// Stores what was found and warns. `unstored` stands in for the database while that cannot be used:
/// a drive that fails may well be the one with our file on it.
fn keep(
    shared: &Arc<Shared>,
    drives: Vec<Look>,
    spaces: Vec<Space>,
    unstored: &mut HashMap<String, Rows>,
) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs() as i64);
    let drives = Arc::new(drives);
    let (tx, rx) = channel();
    let (mine, to) = (drives.clone(), shared.clone());
    shared.write_db(Box::new(move |db| {
        let _ = tx.send(store(db.conn(), now, &mine, &spaces)?);
        let looked: Vec<_> = spaces.into_iter().map(|s| (s.key, s.name)).collect();
        alerts::space(&to, db.conn(), &looked, now);
        Ok(Reply::Done)
    }));
    let warnings = rx.recv().unwrap_or_else(|_| {
        let mut out = Vec::new();
        for (d, h) in drives.iter().filter_map(|d| Some((d, d.health.as_ref()?))) {
            let rows = unstored.entry(d.key.clone()).or_default();
            if let Some(text) = warning(before(rows, now).as_ref(), h) {
                out.push((d.key.clone(), d.name.clone(), text));
            }
            if worth_a_row(rows.last(), h, now) {
                rows.push((now, h.clone()));
            }
        }
        out
    });
    for (key, name, [stored, text]) in warnings {
        let name = clean(&name, 128);
        events::record(
            shared,
            Event {
                t: now,
                until: now,
                kind: Kind::DiskHealth,
                who: Who::Nobody,
                key,
                subject: name.clone(),
                detail: format!("The drive reports: {stored}"), // lang: no
                n: 1,
            },
        );
        shared.notify(Notice::Say {
            title: tf!("Problem with {drive}", drive = name), // lang: max 63
            text,
            warning: true,
        });
    }
}

/// Whether `h` is stored after `last`: once a day, and when something changed.
fn worth_a_row(last: Option<&(i64, Health)>, h: &Health, now: i64) -> bool {
    match last {
        None => true,
        // One failed question does not hide what was known.
        Some(_) if !h.known => false,
        Some((t, old)) => {
            t / DAY != now / DAY || (old.known, old.state, old.errors) != (true, h.state, h.errors)
        }
    }
}

/// What the user has been told, from the rows of a drive in the order of time: every state bit, and
/// the number of errors at the last warning. `errors` is `None` when there was a warning about them
/// today, so a drive that gets worse every hour is one warning a day.
fn before(rows: &[(i64, Health)], now: i64) -> Option<Health> {
    let mut told: Option<Health> = None;
    let mut warned = None;
    for (t, h) in rows.iter().filter(|(_, h)| h.known) {
        let told = told.get_or_insert(Health {
            known: true,
            ..Default::default()
        });
        told.state |= h.state;
        match (told.errors, h.errors) {
            (None, _) => told.errors = h.errors,
            (Some(old), Some(new)) if new > old && warned != Some(t / DAY) => {
                told.errors = h.errors;
                warned = Some(t / DAY);
            }
            _ => {}
        }
    }
    let mut told = told?;
    if warned == Some(now / DAY) {
        told.errors = None;
    }
    Some(told)
}

fn warning(prev: Option<&Health>, cur: &Health) -> Option<Text> {
    let text = || judge(prev, cur);
    Some([lang::english(text)?, text()?])
}

/// The text of the warning, if `cur` is worth one. It goes under the name of the drive.
pub fn judge(prev: Option<&Health>, cur: &Health) -> Option<String> {
    let new = cur.state & !prev.map_or(0, |p| p.state);
    let mut text: Vec<String> = [
        (FAIL_PREDICTED, t!("It expects to fail soon.")),
        (READ_ONLY, t!("It no longer accepts changes.")),
        (UNRELIABLE, t!("It is no longer reliable.")),
        (SPARE_LOW, t!("Its spare memory is almost used up.")),
        (
            BACKUP_FAILED,
            t!("Its protection against power loss has failed."),
        ),
    ]
    .iter()
    .filter(|(bit, _)| new & bit != 0)
    .map(|(_, text)| text.to_string())
    .collect();
    if let (Some(old), Some(now)) = (prev.and_then(|p| p.errors), cur.errors) {
        if now > old {
            text.push(tf!(
                "Its errors went up from {old} to {now}.",
                old = old,
                now = now
            ));
        }
    }
    if text.is_empty() {
        return None;
    }
    text.push(t!("Copy your important files to another drive now.").into());
    Some(text.join(" "))
}

/// The columns `state` to `errors`, from column `at` on.
fn health_from(r: &Row, at: usize) -> rusqlite::Result<Health> {
    let state: i64 = r.get(at)?;
    let number = |at| Ok::<_, rusqlite::Error>(r.get::<_, Option<i64>>(at)?.map(|n| n as u64));
    Ok(Health {
        state: state.max(0) as u32,
        known: state != STATE_UNKNOWN,
        temp_c: r.get(at + 1)?,
        wear: r.get(at + 2)?,
        spare: r.get(at + 3)?,
        hours: number(at + 4)?,
        written: number(at + 5)?,
        errors: number(at + 6)?,
    })
}

const COLS: &str = "state,temp_c,wear,spare,hours,written,errors";

fn store(
    c: &Connection,
    now: i64,
    drives: &[Look],
    spaces: &[Space],
) -> rusqlite::Result<Warnings> {
    let mut warnings = Vec::new();
    let tx = c.unchecked_transaction()?;
    for d in drives {
        let Some(h) = &d.health else { continue };
        // Its twin is not here now, or it is this one: they have been seen together.
        let twin: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM device WHERE kind=?1 AND substr(key,1,length(?2)+2)=?2||'|#')",
            (DEV_DISK, &d.key),
            |r| r.get(0),
        )?;
        let h = if twin { &Health::default() } else { h };
        let dev = device_id(&tx, DEV_DISK, &d.key, &d.name)?;
        // A month, and at least the newest row. A day ahead, in case the clock was put back a
        // little; anything later is from a time when it was wrong.
        let rows: Rows = tx
            .prepare_cached(&format!(
                "SELECT t,{COLS} FROM disk_health WHERE dev=?1 AND t<=?2 AND t>=min(?3,
                 (SELECT max(t) FROM disk_health WHERE dev=?1 AND t<=?2)) ORDER BY t"
            ))?
            .query_map((dev, now + DAY, now - 30 * DAY), |r| {
                Ok((r.get(0)?, health_from(r, 1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        if let Some(text) = warning(before(&rows, now).as_ref(), h) {
            warnings.push((d.key.clone(), d.name.clone(), text));
        }
        if worth_a_row(rows.last(), h, now) {
            let number = |n: Option<u64>| n.map(|n| n as i64);
            let state = if h.known {
                h.state.into()
            } else {
                STATE_UNKNOWN
            };
            tx.prepare_cached(&format!(
                "INSERT OR REPLACE INTO disk_health(dev,t,{COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)"
            ))?
            .execute((
                dev, now, state, h.temp_c, h.wear, h.spare,
                number(h.hours), number(h.written), number(h.errors),
            ))?;
        }
    }
    for s in spaces {
        let dev = device_id(&tx, DEV_VOLUME, &s.key, &s.name)?;
        tx.prepare_cached("INSERT OR REPLACE INTO space(dev,t,free,total) VALUES(?1,?2,?3,?4)")?
            .execute((dev, now, s.free as i64, s.total as i64))?;
    }
    tx.commit()?;
    Ok(warnings)
}

/// For a `recorder::DbJob`.
pub fn latest(c: &Connection) -> rusqlite::Result<Vec<Stored>> {
    let mut sql = c.prepare(&format!(
        "SELECT kind,key,name,t,{COLS} FROM device JOIN disk_health ON dev=id
         WHERE kind=?1 AND t=(SELECT max(t) FROM disk_health WHERE dev=id AND t<=unixepoch()+{DAY})
         UNION ALL
         SELECT kind,key,name,(SELECT max(t) FROM space WHERE dev=id) AS t,
                {STATE_UNKNOWN},NULL,NULL,NULL,NULL,NULL,NULL
         FROM device WHERE kind=?2 AND t IS NOT NULL
         ORDER BY kind,name,key"
    ))?;
    let rows = sql.query_map((DEV_DISK, DEV_VOLUME), |r| {
        Ok(Stored {
            kind: r.get(0)?,
            key: r.get(1)?,
            name: r.get(2)?,
            t: r.get(3)?,
            health: health_from(r, 4)?,
        })
    })?;
    rows.collect()
}

/// Time, free and total bytes of the volume `key`. For a `recorder::DbJob`.
pub fn space(
    c: &Connection,
    key: &str,
    from: i64,
    to: i64,
) -> rusqlite::Result<Vec<(i64, u64, u64)>> {
    let mut sql = c.prepare(
        "SELECT t,free,total FROM space WHERE dev=(SELECT id FROM device WHERE kind=?1 AND key=?2)
         AND t BETWEEN ?3 AND ?4 ORDER BY t",
    )?;
    let rows = sql.query_map((DEV_VOLUME, key, from, to), |r| {
        Ok((
            r.get(0)?,
            r.get::<_, i64>(1)? as u64,
            r.get::<_, i64>(2)? as u64,
        ))
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::recorder::test_dir;
    use std::time::Instant;

    /// The answer of a drive with a health log that has `set` in it.
    fn nvme(set: &[(usize, &[u8])]) -> Vec<u8> {
        let mut b = vec![0u8; 560];
        b[24] = 40;
        b[29] = 2; // 512
        for (at, bytes) in set {
            b[48 + at..48 + at + bytes.len()].copy_from_slice(bytes);
        }
        b
    }

    #[test]
    fn nvme_log() {
        // Of a real drive: 46 C and 24% used. One media error is put in.
        let good: &[(usize, &[u8])] = &[
            (1, &[63, 1, 100, 10, 24]),
            (48, &[6, 14, 112, 11]),
            (128, &[212, 32]),
            (160, &[1]),
            (176, &[233, 108]),
        ];
        let h = decode_nvme(&nvme(good)).unwrap();
        let want = Health {
            state: 0,
            known: true,
            temp_c: Some(46),
            wear: Some(24),
            spare: Some(100),
            hours: Some(8404),
            written: Some(0x0B70_0E06 * 512_000),
            errors: Some(1),
        };
        assert_eq!(
            h, want,
            "the count of log entries, 27881, is not an error count"
        );

        let state = |bits: u8| decode_nvme(&nvme(&[(0, &[bits, 63, 1])])).map(|h| h.state);
        assert_eq!(state(1), Some(SPARE_LOW));
        assert_eq!(state(2), Some(0), "too hot is another event");
        assert_eq!(
            state(0b1_1100),
            Some(UNRELIABLE | READ_ONLY | BACKUP_FAILED)
        );
        assert_eq!(state(0x40), None, "not a health log");

        // No temperature is not -273 degrees, and absurd numbers are not numbers.
        let odd = decode_nvme(&nvme(&[(3, &[200]), (48, &[255; 8]), (160, &[255; 16])])).unwrap();
        assert_eq!((odd.temp_c, odd.spare), (None, None));
        assert_eq!((odd.written, odd.errors), (None, None));
        // Nothing but zeros, or ones, is nonsense and not a healthy or a broken drive.
        assert_eq!(decode_nvme(&nvme(&[])), None);
        assert_eq!(decode_nvme(&nvme(&[(0, &[255; 512])])), None);
        let whole = nvme(good);
        for len in [0, 8, 27, 48, 559] {
            assert_eq!(decode_nvme(&whole[..len]), None, "cut off at {len}");
        }
        let mut far = whole;
        far[24..28].fill(255);
        assert_eq!(decode_nvme(&far), None, "the offset points outside");
    }

    fn smart(fails: bool, attrs: &[(u8, [u8; 6])]) -> Vec<u8> {
        let mut b = vec![0u8; 516];
        b[0] = fails.into();
        for (i, (id, raw)) in attrs.iter().enumerate() {
            let at = 6 + i * 12;
            b[at] = *id;
            b[at + 5..at + 11].copy_from_slice(raw);
        }
        let sum = b[4..].iter().fold(0u8, |s, v| s.wrapping_add(*v));
        b[515] = 0u8.wrapping_sub(sum);
        b
    }

    #[test]
    fn smart_table() {
        let all = [
            (5, [2, 0, 0, 0, 9, 9]),
            (9, [141, 66, 0, 0, 0, 0]),
            (187, [0; 6]),
            (190, [99, 0, 0, 0, 0, 0]),
            (194, [38, 0, 10, 0, 51, 0]),
            (197, [0, 1, 0, 0, 0, 0]),
            (199, [36, 0, 0, 0, 0, 0]),
        ];
        let h = decode_smart(&smart(false, &all)).unwrap();
        assert_eq!((h.state, h.known), (0, true));
        assert_eq!(
            (h.temp_c, h.hours, h.errors),
            (Some(38), Some(17037), Some(258))
        );
        assert_eq!(
            (h.wear, h.spare, h.written),
            (None, None, None),
            "not reported"
        );

        // No attributes at all: a verdict, and nothing else is known.
        let bare = decode_smart(&smart(true, &[])).unwrap();
        let want = Health {
            state: FAIL_PREDICTED,
            known: true,
            ..Default::default()
        };
        assert_eq!(bare, want);
        assert_eq!(
            decode_smart(&smart(false, &[(190, [35, 0, 0, 0, 35, 1])]))
                .unwrap()
                .temp_c,
            Some(35)
        );
        assert_eq!(
            decode_smart(&smart(false, &[(194, [0; 6])]))
                .unwrap()
                .temp_c,
            None
        );
        // A wrong checksum or a short answer: only the verdict counts.
        let mut wrong = smart(true, &all);
        wrong[515] ^= 1;
        assert_eq!(decode_smart(&wrong), Some(want.clone()));
        assert_eq!(decode_smart(&smart(true, &all)[..515]), Some(want));
        assert_eq!(decode_smart(&[1, 0, 0]), None);

        let mut wear = vec![0u8; 56];
        wear[20] = 7;
        assert_eq!(decode_wear(&wear), None, "marked as not valid");
        wear[8] = 29;
        assert_eq!(decode_wear(&wear), Some(7));
        assert_eq!(decode_wear(&wear[..20]), None);
    }

    fn health(state: u32, errors: Option<u64>) -> Health {
        Health {
            state,
            known: true,
            errors,
            ..Default::default()
        }
    }

    #[test]
    fn what_is_worth_a_warning() {
        let warns = |old: Option<Health>, new: Health| judge(old.as_ref(), &new);
        let ok = || health(0, Some(3));
        assert_eq!(warns(None, ok()), None, "errors from before our time");
        assert!(warns(None, health(FAIL_PREDICTED, None)).is_some());
        assert_eq!(warns(Some(ok()), ok()), None);
        assert_eq!(warns(Some(ok()), health(0, Some(2))), None);
        let text = warns(Some(ok()), health(0, Some(5))).unwrap();
        assert!(text.contains("from 3 to 5"), "{text}");
        assert_eq!(
            warns(Some(health(READ_ONLY, None)), health(READ_ONLY, None)),
            None
        );
        let text = warns(
            Some(health(SPARE_LOW, None)),
            health(SPARE_LOW | READ_ONLY, None),
        );
        assert!(!text.unwrap().contains("spare"), "only what is new");
        assert_eq!(warns(Some(health(0, None)), health(0, Some(9))), None);
        assert_eq!(
            warns(Some(ok()), Health::default()),
            None,
            "no answer is not worse"
        );
        assert_eq!(warns(Some(Health::default()), ok()), None);
        let all = FAIL_PREDICTED | SPARE_LOW | UNRELIABLE | READ_ONLY | BACKUP_FAILED;
        assert!(
            warns(None, health(all, None)).unwrap().len() < 256,
            "fits a notification"
        );
    }

    #[test]
    fn a_warning_is_stored_in_english_and_can_be_translated() {
        let ok = health(0, Some(1234));
        let bits = [
            FAIL_PREDICTED,
            READ_ONLY,
            UNRELIABLE,
            SPARE_LOW,
            BACKUP_FAILED,
        ];
        let mut found: Vec<_> = (0..1 << bits.len())
            .map(|set| {
                let on = bits.iter().enumerate().filter(|(i, _)| set >> i & 1 == 1);
                on.fold(0, |all, (_, bit)| all | bit)
            })
            .flat_map(|state| [health(state, Some(1234)), health(state, Some(5678))])
            .collect();
        found.remove(0);
        for h in found {
            let things = h.state.count_ones() + u32::from(h.errors == Some(5678));
            for label in ["The drive reports", "The disk says"] {
                let line = || format!("{label}: {}", warning(Some(&ok), &h).unwrap()[0]);
                let line = crate::events::stored_lines(line);
                // Behind a label alone comes less.
                let shown = lang::within(lang::Lang::Long, || lang::stored(&line).into_owned());
                let whole = shown.len() - line.len() > label.len();
                assert_eq!(whole, things < 3, "{line}");
            }
        }
    }

    fn drive(index: u32, key: &str, health: Option<Health>) -> Look {
        Look {
            index,
            key: key.into(),
            name: "Disk".into(),
            health,
        }
    }

    fn database(name: &str) -> (std::path::PathBuf, db::Db) {
        let dir = test_dir(name);
        let db = db::open(&dir).unwrap().0.unwrap();
        (dir, db)
    }

    #[test]
    fn stored_and_told_once() {
        let (dir, mut db) = database("disks-told");
        let c = db.conn();
        let day = 20_000 * DAY;
        let look = |t: i64, h: Health| {
            let said = store(c, t, &[drive(0, "A|1", Some(h))], &[]).unwrap();
            let rows = c.query_row("SELECT count(*) FROM disk_health", (), |r| r.get(0));
            (said.len(), rows.unwrap())
        };
        assert_eq!(look(day, Health::default()), (0, 1), "nothing is known yet");
        assert_eq!(look(day + 1, health(0, Some(3))), (0, 2));
        assert_eq!(
            look(day + 2, health(0, Some(3))),
            (0, 2),
            "equal on one day: one row"
        );
        assert_eq!(look(day + 3, Health::default()), (0, 2), "hides nothing");
        assert_eq!(look(day + 4, health(0, Some(4))), (1, 3));
        // Worse every hour is one warning a day, and nothing gets lost.
        assert_eq!(look(day + 5, health(0, Some(5))), (0, 4));
        assert_eq!(look(day + 6, health(0, Some(9))), (0, 5));
        assert_eq!(
            look(day + DAY, health(0, Some(9))),
            (1, 6),
            "from 4 to 9, one day later"
        );
        assert_eq!(look(day + 2 * DAY, health(0, Some(9))), (0, 7));
        // Up and down is not news each time.
        assert_eq!(look(day + 3 * DAY, health(0, Some(0))), (0, 8));
        assert_eq!(look(day + 3 * DAY + 1, health(0, Some(9))), (0, 9));
        // A state is told once, also when it comes and goes, and after a year without the drive.
        assert_eq!(look(day + 4 * DAY, health(FAIL_PREDICTED, None)), (1, 10));
        assert_eq!(look(day + 4 * DAY + 1, health(0, None)), (0, 11));
        assert_eq!(
            look(day + 4 * DAY + 2, health(FAIL_PREDICTED, None)),
            (0, 12)
        );
        assert_eq!(look(day + 400 * DAY, health(FAIL_PREDICTED, None)), (0, 13));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stored_and_read_back() {
        let (dir, mut db) = database("disks-read");
        let c = db.conn();
        let full = Health {
            state: SPARE_LOW,
            known: true,
            temp_c: Some(-3),
            wear: Some(101),
            spare: Some(4),
            hours: Some(9),
            written: Some(1 << 60),
            errors: Some(0),
        };
        let volume = |free| Space {
            key: "v".into(),
            name: "C: Windows".into(),
            free,
            total: 100,
        };
        let drives = [
            drive(0, "A|1", Some(full.clone())),
            drive(1, "B|1", Some(health(0, None))),
            drive(2, "C|1", Some(Health::default())),
            drive(3, "D|1", None),
        ];
        store(c, 1000, &drives, &[volume(40)]).unwrap();
        store(c, 5000, &drives, &[volume(30)]).unwrap();
        let all = latest(c).unwrap();
        let got: Vec<_> = all
            .iter()
            .map(|s| (s.kind, s.key.as_str(), s.t, &s.health))
            .collect();
        let want = [
            (DEV_DISK, "A|1", 1000, &full),
            (DEV_DISK, "B|1", 1000, &health(0, None)),
            (DEV_DISK, "C|1", 1000, &Health::default()),
            (DEV_VOLUME, "v", 5000, &Health::default()),
        ];
        assert_eq!(got, want, "a drive that was asleep has no health yet");
        assert_eq!(space(c, "v", 0, 4999).unwrap(), [(1000, 40, 100)]);
        assert_eq!(space(c, "v", 0, 5000).unwrap().len(), 2);
        assert_eq!(space(c, "A|1", 0, 5000).unwrap(), []);
        // A row from a time when the clock was wrong does not stay the newest for years.
        store(
            c,
            9_000_000_000,
            &[drive(0, "A|1", Some(health(0, None)))],
            &[],
        )
        .unwrap();
        assert_eq!(latest(c).unwrap()[0].t, 1000);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn drives_that_look_the_same() {
        let bad = || Some(health(FAIL_PREDICTED, None));
        let drives = tell_apart(vec![
            drive(0, "A|1", bad()),
            drive(1, "USB|0", bad()),
            drive(2, "USB|0", bad()),
            drive(3, "M|#3", bad()),
            drive(4, "M|#4", None),
            drive(5, "N|#5", bad()),
        ]);
        let got: Vec<_> = drives
            .iter()
            .map(|d| (d.key.as_str(), d.health.as_ref().map(|h| h.known)))
            .collect();
        let want = [
            ("A|1", Some(true)),
            ("USB|0", Some(false)),
            ("USB|0|#2", Some(false)),
            ("M|#3", Some(false)),
            ("M|#4", None),
            ("N|#5", Some(true)),
        ];
        assert_eq!(got, want);
        // The twin is unplugged. Whose health this is cannot be told.
        let (dir, mut db) = database("disks-twins");
        store(db.conn(), 1000, &drives, &[]).unwrap();
        let alone = [drive(1, "USB|0", bad()), drive(5, "N|#5", bad())];
        assert_eq!(store(db.conn(), 2000, &alone, &[]).unwrap(), []);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_drive_that_never_answers() {
        let mut helpers = Helpers(HashMap::new());
        let (tx, rx) = channel::<()>();
        let short = Duration::from_millis(50);
        assert_eq!(helpers.ask("1", short, move || rx.recv().is_ok()), None);
        let start = Instant::now();
        assert_eq!(helpers.ask("1", LIMIT, || true), None, "left out");
        assert_eq!(
            helpers.ask("2", LIMIT, || true),
            Some(true),
            "the others go on"
        );
        assert!(start.elapsed() < LIMIT / 2);
        tx.send(()).unwrap();
        let until = Instant::now() + LIMIT;
        while helpers.ask("1", LIMIT, || false) != Some(false) {
            assert!(Instant::now() < until, "asked again once it has come back");
        }
    }

    #[test]
    fn warns_without_a_database() {
        let shared = Shared::new(None);
        let mut unstored = HashMap::new();
        for _ in 0..3 {
            let bad = drive(0, "A|1", Some(health(FAIL_PREDICTED, None)));
            keep(&shared, vec![bad], Vec::new(), &mut unstored);
        }
        assert_eq!(crate::recorder::lock(&shared.notices).len(), 1, "once");
    }

    #[test]
    fn live_drives_and_volumes() {
        for i in 0..MAX_DRIVES {
            read(i).unwrap();
        }
        assert_eq!(read(999).unwrap(), None);
        let spaces: Vec<Space> = volumes().iter().filter_map(|v| space_of(v)).collect();
        assert!(spaces.iter().any(|s| s.name.starts_with("C:")));
        for s in spaces {
            assert!(
                s.free <= s.total && s.key.starts_with(r"\\?\Volume{"),
                "{}",
                s.name
            );
        }
    }

    #[test]
    fn only_drivers_of_windows_are_asked() {
        for own in ["stornvme", "storahci", "StorAHCI"] {
            assert!(may_ask(Some(own)), "{own}");
        }
        // Intel RST and VMD, makers' NVMe, USB cases, storage spaces, Hyper-V, and a prefix.
        for other in [
            "iaStorVD",
            "iaStorAC",
            "iaVROC",
            "vmd",
            "secnvme",
            "nvme",
            "USBSTOR",
            "UASPStor",
            "spaceport",
            "storvsc",
            "stornvme2",
            "",
        ] {
            assert!(!may_ask(Some(other)), "{other}");
        }
        assert!(!may_ask(None), "not known");
        // What such a drive gives is unknown, not a healthy drive.
        let nobody = HANDLE::default();
        assert!(!ask_health(nobody, BusTypeNvme, Some("iaStorVD")).known);
        assert!(!ask_health(nobody, BusTypeNvme, None).known);
    }

    #[test]
    fn live_drivers() {
        assert_eq!(driver(999), None);
        for i in 0..MAX_DRIVES {
            let Ok(h) = open_drive(i) else { continue };
            let (driver, name) = (driver(i), who(*h, i).1);
            println!(
                "{i} {name}: driver {driver:?}, asked {}",
                may_ask(driver.as_deref())
            );
            assert_ne!(driver.as_deref(), Some(""), "{name}");
        }
    }

    /// For the user: compare with CrystalDiskInfo, or with `Get-PhysicalDisk |
    /// Get-StorageReliabilityCounter` as administrator. Changes nothing, needs no rights.
    #[test]
    #[ignore]
    fn pc_disk_health() {
        for i in 0..MAX_DRIVES {
            let Ok(h) = open_drive(i) else { continue };
            let (_, name, _) = who(*h, i);
            println!("{i} {name}: awake {:?}", awake(*h));
            let start = Instant::now();
            match read(i) {
                Ok(Some((_, _, health))) => println!("  {health:?}"),
                other => println!("  {:?}", other.map(|_| "asleep")),
            }
            println!("  {:?}", start.elapsed());
        }
        for s in volumes().iter().filter_map(|v| space_of(v)) {
            println!("{}: {} of {} bytes free", s.name, s.free, s.total);
        }
    }
}
