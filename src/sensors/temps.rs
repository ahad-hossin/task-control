//! Disk temperatures and types. P3.

use std::fs::{File, OpenOptions};
use std::mem::{offset_of, size_of};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeNvme, BusTypeRAID, BusTypeSas, BusTypeSata, BusTypeScsi, BusTypeUsb,
    STORAGE_BUS_TYPE,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
    StorageDeviceTemperatureProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY,
    STORAGE_TEMPERATURE_DATA_DESCRIPTOR, STORAGE_TEMPERATURE_INFO,
};
use windows::Win32::System::Power::GetDevicePowerState;
use windows::Win32::System::IO::DeviceIoControl;

use super::split::Part;
use crate::sample::disk::{identity, keys, MAX_DRIVES};
use crate::system;

/// A temperature is asked for this often, and repeated in between.
const EVERY: Duration = Duration::from_secs(30);

struct Drive {
    index: u32,
    file: File,
    /// As `identity` makes it: two drives can have the same.
    key: String,
    part: Option<Part>,
    asked: Option<Instant>,
    /// Does not answer the temperature query, so its health is read instead, half as often.
    by_health: bool,
    asleep: bool,
    /// See `system::disks::may_ask`.
    may_ask: bool,
    temp: Option<u32>,
}

#[derive(Default)]
pub struct Disks {
    drives: Vec<Drive>,
}

/// Asks the driver for one property. It answers from what it knows or asks the drive's
/// electronics; the medium is not touched.
pub(crate) fn property(file: &File, id: STORAGE_PROPERTY_ID) -> Option<Vec<u8>> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: id,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let (mut buf, mut len) = (vec![0u8; 1024], 0);
    // SAFETY: the pointers and lengths describe `query` and `buf`.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            Some(&mut len),
            None,
        )
    }
    .ok()?;
    buf.truncate(len as usize);
    Some(buf)
}

/// 0.1 °C. Nothing outside of 1 to 125 °C is believed: some drives say 0 for "not known".
fn tenths(celsius: i32) -> Option<u32> {
    (1..=125).contains(&celsius).then(|| celsius as u32 * 10)
}

/// The first sensor of a `STORAGE_TEMPERATURE_DATA_DESCRIPTOR`, which is the drive as a whole.
/// 0x8000 is "not reported".
fn temperature(bytes: &[u8]) -> Option<u32> {
    let half = |at: usize| Some([*bytes.get(at)?, *bytes.get(at + 1)?]);
    let count = u16::from_le_bytes(half(offset_of!(
        STORAGE_TEMPERATURE_DATA_DESCRIPTOR,
        InfoCount
    ))?);
    let at = offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, TemperatureInfo)
        + offset_of!(STORAGE_TEMPERATURE_INFO, Temperature);
    let value = i16::from_le_bytes(half(at)?);
    (count > 0).then_some(())?;
    tenths(value.into())
}

/// `None` for what is not a drive of its own, as a mounted image, and for what does not say.
fn part(bus: STORAGE_BUS_TYPE, seeks: Option<bool>) -> Option<Part> {
    let real = [
        BusTypeAta,
        BusTypeSata,
        BusTypeScsi,
        BusTypeSas,
        BusTypeRAID,
        BusTypeUsb,
    ];
    match seeks {
        _ if bus == BusTypeNvme => Some(Part::Nvme),
        Some(true) if real.contains(&bus) => Some(Part::Hdd),
        Some(false) if real.contains(&bus) => Some(Part::Ssd),
        _ => None,
    }
}

/// Whether the drive runs. `None`: Windows does not say.
fn awake(file: &File) -> Option<bool> {
    let mut on = Default::default();
    // SAFETY: the handle is open and `on` is a local.
    let ok = unsafe { GetDevicePowerState(HANDLE(file.as_raw_handle()), &mut on) };
    ok.as_bool().then_some(on.as_bool())
}

/// The key the sampler has for drive `index`, if it is this drive. A drive that shares its serial
/// number has its number added there or not, see `sample::disk::keys`.
fn sampler_key(keys: &[(u32, String)], index: u32, key: &str) -> Option<String> {
    let theirs = &keys.iter().find(|k| k.0 == index)?.1;
    let same = theirs == key || *theirs == format!("{key}|#{index}");
    same.then(|| theirs.clone())
}

fn open(index: u32) -> Option<Drive> {
    // Access 0, as in `sample::disk`: neither a sleeping drive nor an empty card reader minds.
    let path = format!(r"\\.\PhysicalDrive{index}");
    let file = OpenOptions::new().access_mode(0).open(path).ok()?;
    let about = property(&file, StorageDeviceProperty)?;
    let at = offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
    let bus = i32::from_le_bytes(about.get(at..at + 4)?.try_into().ok()?);
    let at = offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty);
    let seeks = property(&file, StorageDeviceSeekPenaltyProperty);
    let seeks = seeks.and_then(|b| b.get(at).map(|&b| b != 0));
    Some(Drive {
        index,
        key: identity(&about, index).0,
        part: part(STORAGE_BUS_TYPE(bus), seeks),
        file,
        asked: None,
        by_health: false,
        asleep: false,
        may_ask: system::disks::may_ask(system::disks::driver(index).as_deref()),
        temp: None,
    })
}

impl Drive {
    fn due(&self, now: Instant) -> bool {
        let every = if self.by_health { EVERY * 2 } else { EVERY };
        self.asked.is_none_or(|a| now - a >= every)
    }

    fn ask(&mut self, now: Instant) {
        self.asked = Some(now);
        self.temp = None;
        let awake = awake(&self.file);
        self.asleep = awake == Some(false);
        // Where Windows does not say that it runs, it is left alone.
        if awake != Some(true) || !self.may_ask {
            return;
        }
        let answer = property(&self.file, StorageDeviceTemperatureProperty);
        self.temp = answer.and_then(|b| temperature(&b));
        self.by_health = self.temp.is_none();
        if self.by_health {
            if let Ok(Some((key, _, health))) = system::disks::read(self.index) {
                let known = health.temp_c.filter(|_| key == self.key);
                self.temp = known.and_then(tenths);
            }
        }
    }
}

impl Disks {
    /// Finds new drives, and lets go of those that are gone.
    pub fn refresh(&mut self) {
        self.drives.retain(|d| {
            let about = property(&d.file, StorageDeviceProperty);
            about.is_some_and(|b| identity(&b, d.index).0 == d.key)
        });
        for index in 0..MAX_DRIVES {
            if !self.drives.iter().any(|d| d.index == index) {
                self.drives.extend(open(index));
            }
        }
    }

    /// Key as `sample::disk::DiskRaw::key`, and 0.1 °C. Never wakes a sleeping disk.
    ///
    /// Asks at most one drive at a time, so a slow one holds up one second and not six drives'
    /// worth. Call it once a second.
    pub fn read(&mut self) -> Vec<(String, u32)> {
        let now = Instant::now();
        if let Some(d) = self.drives.iter_mut().find(|d| d.due(now)) {
            d.ask(now);
        }
        self.named(|d| d.temp)
    }

    pub fn parts(&self) -> Vec<(String, Part)> {
        self.named(|d| d.part)
    }

    /// Those that Windows has switched off.
    pub fn asleep(&self) -> Vec<String> {
        let all = self.named(|d| d.asleep.then_some(()));
        all.into_iter().map(|a| a.0).collect()
    }

    fn named<T>(&self, of: impl Fn(&Drive) -> Option<T>) -> Vec<(String, T)> {
        let keys = keys();
        let one = |d: &Drive| Some((sampler_key(&keys, d.index, &d.key)?, of(d)?));
        self.drives.iter().filter_map(one).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample;
    use windows::Win32::Storage::FileSystem::{BusTypeSd, BusTypeVirtual};

    #[test]
    fn temperature_from_descriptor() {
        // As the SATA drive of this PC answers.
        let mut d = [0u8; 40];
        (d[0], d[4], d[9], d[10], d[12]) = (40, 40, 0x80, 70, 1);
        (d[26], d[28], d[31]) = (36, 70, 0x80);
        assert_eq!(temperature(&d), Some(360));
        for (low, high, celsius) in [
            (0, 0x80, "not reported"),
            (0, 0, "0, which drives say that do not know it"),
            (0xf6, 0xff, "-10"),
            (126, 0, "126"),
        ] {
            (d[26], d[27]) = (low, high);
            assert_eq!(temperature(&d), None, "{celsius}");
        }
        (d[26], d[27]) = (125, 0);
        assert_eq!(temperature(&d), Some(1250));
        assert_eq!(temperature(&d[..27]), None);
        assert_eq!(temperature(&[]), None);
        d[12] = 0;
        assert_eq!(temperature(&d), None, "no sensor");
    }

    #[test]
    fn types() {
        assert_eq!(part(BusTypeNvme, None), Some(Part::Nvme));
        assert_eq!(part(BusTypeSata, Some(false)), Some(Part::Ssd));
        assert_eq!(part(BusTypeUsb, Some(true)), Some(Part::Hdd));
        assert_eq!(part(BusTypeSata, None), None);
        for bus in [BusTypeVirtual, BusTypeSd] {
            assert_eq!(part(bus, Some(false)), None);
        }
    }

    #[test]
    fn a_temperature_goes_to_the_right_disk_or_to_none() {
        // Drives 1, 2 and 4 have the same serial number; the sampler found 2 first.
        let keys = [
            (0, "A|1".to_string()),
            (1, "USB|0|#1".to_string()),
            (2, "USB|0".to_string()),
            (3, "|#3".to_string()),
        ];
        let of = |index, key: &str| sampler_key(&keys, index, key);
        assert_eq!(of(0, "A|1").unwrap(), "A|1");
        assert_eq!(of(1, "USB|0").unwrap(), "USB|0|#1");
        assert_eq!(of(2, "USB|0").unwrap(), "USB|0");
        assert_eq!(of(3, "|#3").unwrap(), "|#3");
        assert_eq!(of(4, "USB|0"), None, "the sampler has not found it yet");
        assert_eq!(of(0, "B|1"), None, "another drive has the number now");
    }

    #[test]
    #[ignore = "prints the disks of this PC"]
    fn pc_disks() {
        let mut theirs = sample::disk::Disks::default();
        theirs.refresh();
        let mut disks = Disks::default();
        let t = Instant::now();
        disks.refresh();
        println!("found in {:?}", t.elapsed());
        assert_eq!(disks.drives.len(), keys().len());
        for i in 0..disks.drives.len() {
            let before = awake(&disks.drives[i].file);
            let t = Instant::now();
            disks.read();
            let took = t.elapsed();
            let d = &disks.drives[i];
            let after = awake(&d.file);
            println!(
                "{} {}: {:?}, asked {}, {:?} in 0.1 °C, read in {took:?}, running before {before:?} and after {after:?}",
                d.index,
                d.key.split('|').next().unwrap(),
                d.part,
                d.may_ask,
                d.temp,
            );
        }
        let (n, t) = (disks.read().len(), Instant::now());
        disks.read();
        assert!(n > 0 && t.elapsed() < Duration::from_millis(1), "repeated");
        assert_eq!(disks.asleep(), Vec::<String>::new());
    }
}
