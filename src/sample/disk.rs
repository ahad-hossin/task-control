//! Per-disk counters. T5.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::recorder::lock;
use crate::sample::delta::delta;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiskRaw {
    /// Stable key: model plus serial.
    pub key: String,
    pub name: String,
    /// Bytes since the previous read.
    pub read: u64,
    pub write: u64,
    /// Active time, 0.01%.
    pub active: Option<u64>,
    pub response_us: Option<u64>,
}

/// shortcut: drive numbers above 31 are not looked at; raise this if a machine has more.
pub(crate) const MAX_DRIVES: u32 = 32;

/// Number and key of every drive the sampler has now. Which of two drives with the same serial
/// number has the plain key depends on which was found first, so nobody else can work it out.
static KEYS: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

pub(crate) fn keys() -> Vec<(u32, String)> {
    lock(&KEYS).clone()
}

struct Drive {
    index: u32,
    /// Kept open for as long as the drive is there: closing it can switch the counters off.
    handle: HANDLE,
    key: String,
    name: String,
    prev: Option<DISK_PERFORMANCE>,
}

impl Drop for Drive {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this drive and closed only here.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[derive(Default)]
pub struct Disks {
    drives: Vec<Drive>,
}

// SAFETY: the handles are plain kernel handles, used only through `&mut self`.
unsafe impl Send for Disks {}

/// Active time in 0.01%. `None` if no time passed.
fn active(d_idle: u64, d_query: u64) -> Option<u64> {
    (d_query > 0)
        .then(|| (d_query.saturating_sub(d_idle) as u128 * 10_000 / d_query as u128) as u64)
}

/// The NUL-terminated ASCII text at `off`, trimmed. Empty if there is none.
fn text_at(bytes: &[u8], off: u32) -> String {
    let tail = if off == 0 {
        &[]
    } else {
        bytes.get(off as usize..).unwrap_or_default()
    };
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    String::from_utf8_lossy(&tail[..end]).trim().to_string()
}

/// Key and name from a `STORAGE_DEVICE_DESCRIPTOR` in `bytes`.
pub(crate) fn identity(bytes: &[u8], index: u32) -> (String, String) {
    let field = |off: usize| {
        let at = bytes
            .get(off..off + 4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
        text_at(bytes, at)
    };
    let vendor = field(offset_of!(STORAGE_DEVICE_DESCRIPTOR, VendorIdOffset));
    let product = field(offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset));
    let serial = field(offset_of!(STORAGE_DEVICE_DESCRIPTOR, SerialNumberOffset));
    let model = format!("{vendor} {product}").trim().to_string();
    // Without a serial number two drives of one model would share a key, so the number is added.
    let key = if serial.is_empty() {
        format!("{model}|#{index}")
    } else {
        format!("{model}|{serial}")
    };
    let name = if model.is_empty() {
        // Its name in the history too.
        format!("Disk {index}") // lang: no
    } else {
        model
    };
    (key, name)
}

/// `key`, with the drive number added if it is one of `taken`: some USB cases and virtual drives all
/// report the same serial number. Whoever goes through the drives on its own must do the same, in the
/// order of the drive numbers, to get the keys of the device list.
pub(crate) fn unique<'a>(
    key: String,
    index: u32,
    mut taken: impl Iterator<Item = &'a str>,
) -> String {
    if taken.any(|k| k == key) {
        format!("{key}|#{index}")
    } else {
        key
    }
}

fn between(prev: &DISK_PERFORMANCE, cur: &DISK_PERFORMANCE, key: &str, name: &str) -> DiskRaw {
    let grew = |p: i64, c: i64| (c as u64).checked_sub(p as u64);
    let ops = cur.ReadCount.wrapping_sub(prev.ReadCount) as u64
        + cur.WriteCount.wrapping_sub(prev.WriteCount) as u64;
    let busy = grew(prev.ReadTime, cur.ReadTime).zip(grew(prev.WriteTime, cur.WriteTime));
    DiskRaw {
        key: key.to_string(),
        name: name.to_string(),
        read: delta(Some(prev.BytesRead as u64), cur.BytesRead as u64, false),
        write: delta(
            Some(prev.BytesWritten as u64),
            cur.BytesWritten as u64,
            false,
        ),
        active: grew(prev.IdleTime, cur.IdleTime)
            .zip(grew(prev.QueryTime, cur.QueryTime))
            .and_then(|(idle, query)| active(idle, query)),
        // Times are in 100 ns.
        response_us: busy.filter(|_| ops > 0).map(|(r, w)| (r + w) / ops / 10),
    }
}

impl Disks {
    /// Finds new drives. Called at start and every 60 s.
    pub fn refresh(&mut self) {
        for index in 0..MAX_DRIVES {
            if self.drives.iter().any(|d| d.index == index) {
                continue;
            }
            let path: Vec<u16> = format!(r"\\.\PhysicalDrive{index}")
                .encode_utf16()
                .chain([0])
                .collect();
            // Access 0 asks for no read or write right. Nothing here reads the medium, so a
            // sleeping drive stays asleep and an empty card reader cannot block.
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            // SAFETY: `path` is NUL-terminated and outlives the call.
            let opened = unsafe {
                CreateFileW(
                    PCWSTR(path.as_ptr()),
                    0,
                    share,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            };
            let Ok(handle) = opened else { continue };

            let query = STORAGE_PROPERTY_QUERY {
                PropertyId: StorageDeviceProperty,
                QueryType: PropertyStandardQuery,
                ..Default::default()
            };
            let mut buf = [0u8; 1024];
            let mut len = 0u32;
            // SAFETY: the pointers and lengths describe `query` and `buf`.
            let ok = unsafe {
                DeviceIoControl(
                    handle,
                    IOCTL_STORAGE_QUERY_PROPERTY,
                    Some((&raw const query).cast()),
                    size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                    Some(buf.as_mut_ptr().cast()),
                    buf.len() as u32,
                    Some(&mut len),
                    None,
                )
            }
            .is_ok();
            let known = if ok {
                &buf[..(len as usize).min(buf.len())]
            } else {
                &[]
            };
            let (key, name) = identity(known, index);
            let key = unique(key, index, self.drives.iter().map(|d| d.key.as_str()));
            self.drives.push(Drive {
                index,
                handle,
                key,
                name,
                prev: None,
            });
        }
        self.drives.sort_by_key(|d| d.index);
        self.publish();
    }

    fn publish(&self) {
        let keys = self.drives.iter().map(|d| (d.index, d.key.clone()));
        *lock(&KEYS) = keys.collect();
    }

    /// One entry per drive that has a previous reading. A drive whose query fails is dropped
    /// until the next `refresh`.
    pub fn read(&mut self) -> Vec<DiskRaw> {
        let before = self.drives.len();
        let mut out = Vec::with_capacity(before);
        self.drives.retain_mut(|d| {
            let mut perf = DISK_PERFORMANCE::default();
            let size = size_of::<DISK_PERFORMANCE>() as u32;
            let mut len = 0u32;
            // SAFETY: the pointer and length describe `perf`.
            let ok = unsafe {
                let out: *mut c_void = (&raw mut perf).cast();
                DeviceIoControl(
                    d.handle,
                    IOCTL_DISK_PERFORMANCE,
                    None,
                    0,
                    Some(out),
                    size,
                    Some(&mut len),
                    None,
                )
            }
            .is_ok();
            if !ok || len != size {
                return false;
            }
            if let Some(prev) = d.prev.replace(perf) {
                out.push(between(&prev, &perf, &d.key, &d.name));
            }
            true
        });
        if self.drives.len() != before {
            self.publish();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_rules() {
        assert_eq!(active(250, 1000), Some(7500));
        assert_eq!(
            active(1200, 1000),
            Some(0),
            "idle above the query time is 0, not negative"
        );
        assert_eq!(active(0, 1000), Some(10_000));
        assert_eq!(active(1000, 1000), Some(0));
        assert_eq!(active(0, 0), None);
        assert_eq!(active(u64::MAX / 4, u64::MAX), Some(7500));
    }

    fn perf(
        bytes: (i64, i64),
        times: (i64, i64),
        idle: i64,
        counts: (u32, u32),
        query: i64,
    ) -> DISK_PERFORMANCE {
        DISK_PERFORMANCE {
            BytesRead: bytes.0,
            BytesWritten: bytes.1,
            ReadTime: times.0,
            WriteTime: times.1,
            IdleTime: idle,
            ReadCount: counts.0,
            WriteCount: counts.1,
            QueryTime: query,
            ..Default::default()
        }
    }

    #[test]
    fn difference_of_two_readings() {
        const SEC: i64 = 10_000_000;
        let a = perf(
            (1000, 5000),
            (300, 700),
            10 * SEC,
            (10, u32::MAX),
            100 * SEC,
        );
        // Two seconds later (a read in between failed): 6 operations took 12 ms in all.
        let b = perf(
            (1500, 5000),
            (40_300, 80_700),
            11 * SEC + SEC / 2,
            (14, 1),
            102 * SEC,
        );
        let d = between(&a, &b, "k", "n");
        assert_eq!((d.key.as_str(), d.name.as_str()), ("k", "n"));
        assert_eq!((d.read, d.write), (500, 0));
        assert_eq!(d.active, Some(2500), "over the two seconds, not one");
        assert_eq!(d.response_us, Some(2000));

        // Nothing happened: no response time, not zero.
        let idle = perf(
            (1500, 5000),
            (40_300, 80_700),
            12 * SEC + SEC / 2,
            (14, 1),
            103 * SEC,
        );
        let d = between(&b, &idle, "k", "n");
        assert_eq!(
            (d.read, d.write, d.active, d.response_us),
            (0, 0, Some(0), None)
        );

        // Counters went backwards: 0 bytes and unknown times.
        let d = between(&b, &a, "k", "n");
        assert_eq!((d.read, d.write, d.active), (0, 0, None));
        assert_eq!(between(&a, &a, "k", "n").active, None);
    }

    #[test]
    fn identity_from_descriptor() {
        let mut d = [0u8; 128];
        let set = |d: &mut [u8], field: usize, at: u32, text: &[u8]| {
            d[field..field + 4].copy_from_slice(&at.to_le_bytes());
            d[at as usize..at as usize + text.len()].copy_from_slice(text);
        };
        set(
            &mut d,
            offset_of!(STORAGE_DEVICE_DESCRIPTOR, VendorIdOffset),
            40,
            b"ACME    \0",
        );
        set(
            &mut d,
            offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset),
            50,
            b"Fast SSD 1TB  \0",
        );
        set(
            &mut d,
            offset_of!(STORAGE_DEVICE_DESCRIPTOR, SerialNumberOffset),
            70,
            b"  S3R1AL\0",
        );
        assert_eq!(
            identity(&d, 3),
            (
                "ACME Fast SSD 1TB|S3R1AL".to_string(),
                "ACME Fast SSD 1TB".to_string()
            )
        );

        // No vendor and no serial number, as NVMe and virtual drives often report.
        let mut d = [0u8; 128];
        set(
            &mut d,
            offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset),
            50,
            b"Virtual Disk\0",
        );
        assert_eq!(
            identity(&d, 3),
            ("Virtual Disk|#3".to_string(), "Virtual Disk".to_string())
        );

        // The query failed, the answer is cut short, or its offsets point outside it.
        assert_eq!(identity(&[], 3), ("|#3".to_string(), "Disk 3".to_string()));
        assert_eq!(identity(&d[..14], 3).1, "Disk 3");
        assert_eq!(
            identity(&d[..60], 3).1,
            "Virtual Di",
            "text stops at the end of the answer"
        );
        d[offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset)..][..4]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(identity(&d, 3).1, "Disk 3");
        assert_eq!(text_at(b"abc", 3), "");
        assert_eq!(text_at(b"abc", 4), "");
    }

    #[test]
    fn drives_with_the_same_serial_number() {
        fn keys(drives: &[Drive]) -> impl Iterator<Item = &str> {
            drives.iter().map(|d| d.key.as_str())
        }
        let mut drives = Vec::new();
        for index in 0..3 {
            let key = unique("USB|0123".into(), index, keys(&drives));
            drives.push(Drive {
                index,
                handle: Default::default(),
                key,
                name: "USB".into(),
                prev: None,
            });
        }
        let all: Vec<&str> = keys(&drives).collect();
        assert_eq!(all, ["USB|0123", "USB|0123|#1", "USB|0123|#2"]);
        assert_eq!(unique("USB|9".into(), 3, keys(&drives)), "USB|9");
    }

    #[test]
    fn live_at_least_one_disk() {
        let mut disks = Disks::default();
        disks.refresh();
        assert!(disks.read().is_empty(), "the first read is a baseline");
        std::thread::sleep(std::time::Duration::from_millis(200));
        disks.refresh();
        let read = disks.read();
        println!("{read:?}");
        assert!(!read.is_empty());
        let published: Vec<String> = keys().into_iter().map(|k| k.1).collect();
        assert!(read.iter().all(|d| published.contains(&d.key)));
        for d in &read {
            assert!(!d.key.is_empty() && !d.name.is_empty());
            assert!(d.active.is_some_and(|a| a <= 10_000), "{d:?}");
        }
        let mut keys: Vec<&str> = read.iter().map(|d| d.key.as_str()).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), read.len(), "keys are unique");
    }
}
