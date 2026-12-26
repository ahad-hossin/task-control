//! Energy of the CPU and of NVIDIA graphics cards. P3.
//!
//! Both sources keep a running total, so what a late or missed read did not see is in the next one.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Power::{
    EMI_CHANNEL_MEASUREMENT_DATA, EMI_METADATA_SIZE, EMI_VERSION, EMI_VERSION_V2,
    GUID_DEVICE_ENERGY_METER, IOCTL_EMI_GET_MEASUREMENT, IOCTL_EMI_GET_METADATA,
    IOCTL_EMI_GET_METADATA_SIZE, IOCTL_EMI_GET_VERSION,
};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

/// Sends a control code that has no input. Returns the number of bytes in `out`.
fn ask(file: &File, code: u32, out: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    // SAFETY: the handle is open, and the pointer and length describe `out`.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            code,
            None,
            0,
            Some(out.as_mut_ptr().cast()),
            out.len() as u32,
            Some(&mut len),
            None,
        )
    }
    .is_ok()
    .then_some((len as usize).min(out.len()))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// Names of the channels in an `EMI_METADATA_V2`, in order. `None` if it is cut short or counts in
/// another unit than 10⁻¹² Wh. The entries have no fixed size and are not aligned.
fn channels(meta: &[u8]) -> Option<Vec<String>> {
    // Two names of 16 characters and the revision come first.
    let count = u16_at(meta, 66)?;
    let mut at = 68;
    let mut out = Vec::new();
    for _ in 0..count {
        let unit = meta.get(at..at + 4)?;
        let size = usize::from(u16_at(meta, at + 4)?);
        let name = meta.get(at + 6..at + 6 + size)?;
        if unit != [0; 4] {
            return None;
        }
        let wide: Vec<u16> = name
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        out.push(String::from_utf16_lossy(&wide));
        at += 6 + size;
    }
    Some(out)
}

/// 10⁻¹² Wh to 0.1 J. Of a running total, so nothing is lost by rounding down.
fn dj(pwh: u128) -> u64 {
    u64::try_from(pwh * 36 / 1_000_000_000).unwrap_or(u64::MAX)
}

/// Paths of the energy meters that are there. One per core on a Ryzen.
fn interfaces() -> Vec<Vec<u16>> {
    let (guid, none) = (&GUID_DEVICE_ENERGY_METER, PCWSTR::null());
    let mut len = 0;
    // SAFETY: plain calls; the buffer is passed with its length.
    let buf = unsafe {
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        if CM_Get_Device_Interface_List_SizeW(&mut len, guid, none, flags) != CR_SUCCESS {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(guid, none, &mut buf, flags) != CR_SUCCESS {
            return Vec::new();
        }
        buf
    };
    let paths = buf.split(|&c| c == 0).filter(|p| !p.is_empty());
    paths.map(<[u16]>::to_vec).collect()
}

struct Meter {
    file: File,
    /// Of the packages among its channels.
    at: Vec<usize>,
    channels: usize,
}

/// Windows' energy meter device.
pub struct Cpu {
    meters: Vec<Meter>,
}

impl Cpu {
    pub fn open() -> Option<Cpu> {
        let mut seen: Vec<String> = Vec::new();
        let mut meters = Vec::new();
        for path in interfaces() {
            let Some((file, names)) = open_meter(&path) else {
                continue;
            };
            let mut at = Vec::new();
            for (i, name) in names.iter().enumerate() {
                // Were a package named by two meters it would count twice.
                if name.ends_with("_PKG") && !seen.contains(name) {
                    seen.push(name.clone());
                    at.push(i);
                }
            }
            if !at.is_empty() {
                let channels = names.len();
                meters.push(Meter { file, at, channels });
            }
        }
        (!meters.is_empty()).then_some(Cpu { meters })
    }

    /// 0.1 J since the start, all processors together.
    pub fn read(&mut self) -> Option<u64> {
        const ONE: usize = size_of::<EMI_CHANNEL_MEASUREMENT_DATA>();
        let mut sum = 0u128;
        for m in &self.meters {
            let mut out = vec![0u8; m.channels * ONE];
            if ask(&m.file, IOCTL_EMI_GET_MEASUREMENT, &mut out)? != out.len() {
                return None;
            }
            for i in &m.at {
                // The energy comes first, then the time.
                let energy = out[i * ONE..][..8].try_into().ok()?;
                sum += u128::from(u64::from_le_bytes(energy));
            }
        }
        Some(dj(sum))
    }
}

fn open_meter(path: &[u16]) -> Option<(File, Vec<String>)> {
    let path = String::from_utf16(path).ok()?;
    let file = OpenOptions::new().read(true).open(path).ok()?;
    let mut version = [0u8; size_of::<EMI_VERSION>()];
    ask(&file, IOCTL_EMI_GET_VERSION, &mut version)?;
    if u32::from(u16::from_le_bytes(version)) != EMI_VERSION_V2 {
        return None;
    }
    let mut size = [0u8; size_of::<EMI_METADATA_SIZE>()];
    ask(&file, IOCTL_EMI_GET_METADATA_SIZE, &mut size)?;
    let mut meta = vec![0u8; u32::from_le_bytes(size).min(1 << 16) as usize];
    let len = ask(&file, IOCTL_EMI_GET_METADATA, &mut meta)?;
    let names = channels(&meta[..len])?;
    Some((file, names))
}

/// Watts summed up over time.
#[derive(Default)]
struct Summed {
    last: Option<(Instant, u32)>,
    uj: u64,
}

impl Summed {
    /// The total in 0.1 J after a reading of `mw`. The time since the one before counts with the
    /// average of both; over more than 2.5 s nothing is known.
    fn add(&mut self, now: Instant, mw: u32) -> u64 {
        if let Some((then, was)) = self.last.replace((now, mw)) {
            let time = now - then;
            if time <= Duration::from_millis(2500) {
                let mean2 = u128::from(was) + u128::from(mw);
                self.uj += (mean2 * time.as_micros() / 2000) as u64;
            }
        }
        self.uj / 100_000
    }
}

/// What a card may take.
#[derive(PartialEq, Debug)]
struct Limit {
    /// The part of the device's key that says what card it is.
    id: String,
    /// mW. `None`: not known.
    mw: Option<u32>,
}

/// How often a changed limit is noticed.
const LIMIT_EVERY: Duration = Duration::from_secs(3600);

/// Watts of NVIDIA graphics cards: the share of the power limit that Windows reports, times the
/// limit in watts, summed up here.
///
/// NVIDIA's own library knows the energy, but it takes 20 MB in the process that loads it and
/// gives them back only when that ends. So it is not loaded: `nvidia-smi`, which comes with every
/// driver, is asked for the limit. A card of another maker is not counted.
pub struct Nvidia {
    /// `nvidia-smi` at work.
    child: Option<Child>,
    asked: Instant,
    limits: Vec<Limit>,
    sum: Summed,
}

impl Drop for Nvidia {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The lines of `nvidia-smi`: device, card maker, limit in force, limit as built, in W.
fn limits(text: &str) -> Vec<Limit> {
    let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x")?, 16).ok();
    let mw = |s: &str| {
        let w = s.parse::<f64>().ok()?;
        (1.0..=5000.0).contains(&w).then_some((w * 1000.0) as u32)
    };
    let line = |l: &str| {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        let &[device, card, now, built] = &f[..] else {
            return None;
        };
        let (device, card) = (hex(device)?, hex(card)?);
        // shortcut: nobody says whether the share is of the limit in force or of the one the card
        // was built with, so with a changed limit the watts are unknown. Try it on a card with a
        // changed limit to lift this.
        let mw = mw(now).filter(|&n| mw(built) == Some(n));
        let (vendor, model) = (device & 0xffff, device >> 16);
        let id = format!("VEN_{vendor:04X}&DEV_{model:04X}&SUBSYS_{card:08X}");
        Some(Limit { id, mw })
    };
    text.lines().filter_map(line).collect()
}

/// Watts of all NVIDIA cards together, mW. `None` if there is none or one is not known.
fn watts(limits: &[Limit], perf: &[(String, Option<u32>, Option<u32>)]) -> Option<u32> {
    let cards = perf.iter().filter(|c| c.0.contains("VEN_10DE&"));
    let one = |(key, _, share): &(String, Option<u32>, Option<u32>)| {
        let mut mine = limits.iter().filter(|l| key.contains(&l.id));
        let limit = mine.next()?.mw?;
        // Two cards of one kind cannot be told apart, so they must agree.
        mine.all(|l| l.mw == Some(limit)).then_some(())?;
        u32::try_from(u64::from(limit) * u64::from((*share)?) / 1000).ok()
    };
    cards.map(one).reduce(|a, b| a?.checked_add(b?))?
}

/// Starts `nvidia-smi` of the Windows system folder, without a window. It gets no environment but
/// what it needs, because ours can come from the user, and we run as administrator.
fn start_smi(args: &[&str]) -> Option<Child> {
    let mut dir = [0u16; 300];
    // SAFETY: the buffer is passed with its length; the text is copied before it is freed.
    let (len, programs) = unsafe {
        let len = GetSystemWindowsDirectoryW(Some(&mut dir)) as usize;
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).ok()?;
        let text = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        (len, text.ok()?)
    };
    let windows = String::from_utf16(dir.get(..len).filter(|d| !d.is_empty())?).ok()?;
    let system = format!("{windows}\\System32");
    Command::new(format!("{system}\\nvidia-smi.exe"))
        .args(args)
        .current_dir(system)
        .env_clear()
        .env("SystemRoot", windows)
        .env("ProgramFiles", programs)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .ok()
}

fn ask_limits() -> Option<Child> {
    start_smi(&[
        "--query-gpu=pci.device_id,pci.sub_device_id,enforced.power.limit,power.default_limit",
        "--format=csv,noheader,nounits",
    ])
}

impl Nvidia {
    /// `None` where there is no NVIDIA driver. Does not wait for the limit.
    pub fn open() -> Option<Nvidia> {
        Some(Nvidia {
            child: Some(ask_limits()?),
            asked: Instant::now(),
            limits: Vec::new(),
            sum: Summed::default(),
        })
    }

    /// Takes what `Gpus::perf` says now. Returns 0.1 J since the start, all cards together; `None`
    /// while that is not known. The load of a card jumps, so call it `SAMPLES` times a second.
    pub fn add(
        &mut self,
        now: Instant,
        perf: &[(String, Option<u32>, Option<u32>)],
    ) -> Option<u64> {
        if let Some(c) = &mut self.child {
            if matches!(c.try_wait(), Ok(Some(_)) | Err(_)) {
                let mut text = String::new();
                if let Some(mut out) = c.stdout.take() {
                    let _ = out.read_to_string(&mut text);
                }
                self.limits = limits(&text);
                self.child = None;
            }
        } else if now - self.asked >= LIMIT_EVERY {
            self.asked = now;
            self.child = ask_limits();
        }
        match watts(&self.limits, perf) {
            Some(mw) => Some(self.sum.add(now, mw)),
            None => {
                self.sum.last = None;
                None
            }
        }
    }
}

/// How often a second the share of a graphics card has to be read. Against the energy that the
/// driver counts, an RTX 5080 at 25 to 60 W came out 4.7 % too low with 1, 1.2 % with 4 and 0.5 %
/// with 10.
pub const SAMPLES: u32 = 4;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::gpu::Gpus;

    /// `EMI_METADATA_V2` with these channels.
    fn meta(names: &[&str]) -> Vec<u8> {
        let mut m = vec![0u8; 66];
        m.extend((names.len() as u16).to_le_bytes());
        for name in names {
            let wide: Vec<u8> = name
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            m.extend([0; 4]);
            m.extend((wide.len() as u16).to_le_bytes());
            m.extend(wide);
        }
        m
    }

    #[test]
    fn channel_names() {
        // As core 0 of the Ryzen 9 9900X has them.
        let names = ["RAPL_Package0_PKG", "RAPL_Package0_Core0_CORE"];
        let m = meta(&names);
        assert_eq!(channels(&m).unwrap(), names);
        for cut in 0..m.len() {
            assert_eq!(channels(&m[..cut]), None, "cut at {cut}");
        }
        let mut unit = m.clone();
        unit[68] = 1;
        assert_eq!(channels(&unit), None);
        assert_eq!(channels(&meta(&[])).unwrap(), Vec::<String>::new());
        assert_eq!(size_of::<EMI_CHANNEL_MEASUREMENT_DATA>(), 16);
    }

    #[test]
    fn energy_without_drift() {
        // 1 Wh is 3600 J.
        assert_eq!(dj(1_000_000_000_000), 36_000);
        assert_eq!(dj(27_777_777), 0);
        assert_eq!(dj(27_777_778), 1);
        assert_eq!(dj(u128::from(u64::MAX)), 664_082_786_653);
        // 100,000 steps of 0.03 J, of which each alone would be rounded to nothing.
        let step = 8_333_333_u128;
        let mut given = 0;
        for i in 0..100_000 {
            given += dj(step * (i + 1)) - dj(step * i);
        }
        assert_eq!(given, dj(step * 100_000));
        assert_eq!(given, 29_999);
    }

    #[test]
    fn watts_summed_over_time() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut s = Summed::default();
        assert_eq!(s.add(at(0), 100_000), 0);
        assert_eq!(s.add(at(1000), 100_000), 1000);
        assert_eq!(s.add(at(1500), 300_000), 2000);
        // A gap: what was used in it is not known.
        assert_eq!(s.add(at(60_000), 300_000), 2000);
        // 100,000 readings of 40 mW, 0.01 J each, come to 1000 J.
        let mut s = Summed::default();
        for i in 0..=100_000 {
            s.add(at(i * 250), 40);
        }
        assert_eq!(s.uj / 100_000, 10_000);
    }

    #[test]
    fn limits_and_shares() {
        let line = "0x2C0210DE, 0x20961DD5, 360.00, 360.00\r\n";
        let known = limits(line);
        let id = "VEN_10DE&DEV_2C02&SUBSYS_20961DD5".to_string();
        assert_eq!(
            known,
            [Limit {
                id,
                mw: Some(360_000)
            }]
        );
        for bad in [
            "",
            "Failed to initialize NVML: Unknown Error",
            "a,b,c,d",
            "0x1, 0x2, 3",
        ] {
            assert_eq!(limits(bad), []);
        }
        let card = |rest: &str, share| {
            let key = format!("PCI\\VEN_10DE&DEV_2C02&SUBSYS_20961DD5&REV_A1\\{rest}");
            (key, Some(390), share)
        };
        let other = ("PCI\\VEN_1002&DEV_13C0\\4".to_string(), None, None);
        let w = |limits: &[Limit], cards: &[_]| watts(limits, cards);
        assert_eq!(w(&known, &[card("1", Some(92))]), Some(33_120));
        assert_eq!(
            w(&known, &[card("1", Some(92)), other.clone()]),
            Some(33_120)
        );
        assert_eq!(
            w(&known, &[card("1", Some(92)), card("2", Some(8))]),
            Some(36_000)
        );
        // Nothing is made up for a card that says nothing.
        assert_eq!(w(&known, &[card("1", Some(92)), card("2", None)]), None);
        assert_eq!(w(&known, &[other]), None);
        assert_eq!(w(&known, &[]), None);
        assert_eq!(w(&[], &[card("1", Some(92))]), None);
        // A limit that is not the one the card came with, one that is not known, and two that differ.
        for text in [
            line.replacen("360.00", "300.00", 1),
            line.replacen("360.00", "[N/A]", 1),
            format!("{line}{}", line.replace("360", "320")),
        ] {
            assert_eq!(w(&limits(&text), &[card("1", Some(92))]), None, "{text}");
        }
    }

    /// Whatever this machine has: nothing panics, totals only grow, and nothing stays open.
    #[test]
    fn meters_of_any_machine() {
        let mut cpu = Cpu::open();
        let a = cpu.as_mut().and_then(Cpu::read);
        std::thread::sleep(Duration::from_millis(20));
        let b = cpu.as_mut().and_then(Cpu::read);
        assert!(a <= b, "{a:?} {b:?}");
        drop(Nvidia::open());
    }

    fn handles() -> u32 {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut n = 0;
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) }.unwrap();
        n
    }

    #[test]
    #[ignore = "opens every source of this PC 1,000 times"]
    fn no_handle_is_left() {
        let mut gpus = Gpus::default();
        gpus.refresh();
        let round = |gpus: &mut Gpus| {
            gpus.perf();
            Cpu::open().and_then(|mut c| c.read());
        };
        round(&mut gpus);
        drop(Nvidia::open());
        let before = handles();
        for _ in 0..1000 {
            round(&mut gpus);
        }
        for _ in 0..20 {
            drop(Nvidia::open());
        }
        println!("handles {before} -> {}", handles());
        assert!(handles() <= before + 5);
    }

    /// Prints our watts beside Windows' energy counter and `nvidia-smi`, for 15 s.
    #[test]
    #[ignore = "needs this PC's meters"]
    fn pc_meters() {
        let mut gpus = Gpus::default();
        gpus.refresh();
        let (mut cpu, mut gpu) = (Cpu::open().unwrap(), Nvidia::open().unwrap());
        let begin = Instant::now();
        while gpu.add(Instant::now(), &gpus.perf()).is_none() {
            assert!(begin.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        println!(
            "the limit was known after {:?}: {:?}",
            begin.elapsed(),
            gpu.limits
        );
        let counter = Command::new("typeperf")
            .args([r"\Energy Meter(RAPL_Package0_PKG)\Power", "-sc", "15"])
            .stdout(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let mut smi = start_smi(&[
            "--query-gpu=power.draw",
            "--format=csv,noheader,nounits",
            "--loop=1",
        ])
        .unwrap();
        let start = (
            cpu.read().unwrap(),
            gpu.add(Instant::now(), &gpus.perf()).unwrap(),
        );
        let begin = Instant::now();
        let (mut was, mut now) = ((begin, start), start);
        let mut spent = [Duration::ZERO; 3];
        for i in 1..=15 * SAMPLES {
            let next = begin + Duration::from_secs(1) * i / SAMPLES;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            let t = [Instant::now(), {
                now.1 = gpu.add(Instant::now(), &gpus.perf()).unwrap();
                Instant::now()
            }];
            spent[0] += t[1] - t[0];
            if i % SAMPLES == 0 {
                now.0 = cpu.read().unwrap();
                spent[1] += t[1].elapsed();
                let secs = was.0.elapsed().as_secs_f64() * 10.0;
                let (c, g) = (now.0 - was.1 .0, now.1 - was.1 .1);
                println!("CPU {:.1} W, GPU {:.1} W", c as f64 / secs, g as f64 / secs);
                was = (Instant::now(), now);
            }
        }
        let secs = begin.elapsed().as_secs_f64() * 10.0;
        smi.kill().unwrap();
        let mean = |text: &[u8], last: &dyn Fn(&str) -> Option<f64>| {
            let text = String::from_utf8_lossy(text);
            let all: Vec<f64> = text.lines().filter_map(last).collect();
            (all.iter().sum::<f64>() / all.len() as f64, all.len())
        };
        let theirs = smi.wait_with_output().unwrap().stdout;
        let nvidia = mean(&theirs, &|l| l.trim().parse().ok());
        let theirs = counter.wait_with_output().unwrap().stdout;
        let windows = mean(&theirs, &|l| {
            l.split(',').nth(1)?.trim_matches('"').parse().ok()
        });
        let (c, g) = (now.0 - start.0, now.1 - start.1);
        println!(
            "average: CPU {:.1} W, Windows' counter {:.1} W ({} values); GPU {:.1} W, nvidia-smi {:.1} W ({})",
            c as f64 / secs,
            windows.0 / 1000.0,
            windows.1,
            g as f64 / secs,
            nvidia.0,
            nvidia.1
        );
        println!(
            "time: GPU share {:?}, CPU energy {:?} per read",
            spent[0] / (15 * SAMPLES),
            spent[1] / 15
        );
    }
}
