//! CPU temperature through the PawnIO driver. P1.
//!
//! The driver runs small signed modules. Ours can do more than we need, so only this file talks to
//! it, and all it ever asks is the one request `REQUEST`: read the temperature register.

use std::arch::x86_64::__cpuid;
use std::ffi::c_void;

use windows::core::{w, Error, Owned, Result as WinResult, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND,
    GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateMutexExW, ReleaseMutex, WaitForSingleObject, MUTEX_MODIFY_STATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::System::IO::DeviceIoControl;

pub use super::driver::{remove, Removal};
use crate::single::Sd;

const DEVICE: PCWSTR = w!(r"\\.\GLOBALROOT\Device\PawnIO");
/// Input: a module. It stays with the handle.
const LOAD: u32 = 0xA1B2_2084;
/// Input: the name of a function in 32 bytes, then its numbers. Output: numbers.
const RUN: u32 = 0xA1B2_2104;

static MODULE: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");
/// As in assets/pawnio/README.txt.
const MODULE_SHA256: [u8; 32] = [
    0xda, 0xe7, 0x46, 0x15, 0x76, 0x1b, 0x78, 0xbd, 0xf0, 0x64, 0xdf, 0xb3, 0xe1, 0x36, 0x25, 0x2d,
    0xdc, 0xc6, 0xfc, 0x72, 0x7d, 0x88, 0xf1, 0x47, 0x38, 0xd0, 0xe5, 0x80, 0x0d, 0x42, 0x7a, 0x91,
];

/// The only request: the register `THM_TCON_CUR_TMP`, which holds the CPU temperature.
const REQUEST: [u8; 40] = {
    let (name, register) = (b"ioctl_read_smn", 0x0005_9800u64.to_le_bytes());
    let mut r = [0; 40];
    let mut i = 0;
    while i < name.len() {
        r[i] = name[i];
        i += 1;
    }
    i = 0;
    while i < 8 {
        r[32 + i] = register[i];
        i += 1;
    }
    r
};

/// The name under which monitoring programs take turns, because reading the register takes two steps.
const TURN: PCWSTR = w!(r"Global\Access_PCI");
/// For everyone, as the others do: programs without administrator rights take turns here too.
const TURN_SDDL: &str = "D:(A;;0x1f0001;;;BA)(A;;0x1f0001;;;SY)(A;;0x100001;;;WD)";

/// What the CPU temperature is doing. Kept in `Shared::cpu_temp`.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum State {
    #[default]
    Off,
    /// Being switched on or off.
    Working,
    Ready {
        version: String,
        /// Set up by us, so removed with us.
        ours: bool,
    },
    NotInstalled,
    /// The driver is there and does not work; the reason in words.
    NoAnswer(String),
    /// Not for this processor.
    Unsupported,
}

/// While this is open, nobody can remove the driver.
pub struct Pawn {
    device: Owned<HANDLE>,
    turn: Owned<HANDLE>,
}

impl Pawn {
    /// Uses the driver that is there, whoever set it up. The error is never `Off` or `Working`.
    pub fn open() -> Result<Pawn, State> {
        if !cpu_known() {
            return Err(State::Unsupported);
        }
        let mut pawn = Pawn {
            device: device().map_err(|e| refused(&e))?,
            turn: turn().map_err(|e| {
                no_answer(
                    t!("Another program keeps Task Control from taking turns."),
                    &e,
                )
            })?,
        };
        load(*pawn.device)?;
        // Each try waits for its turn, so another program that reads right now does no harm.
        if (0..10).all(|_| pawn.cpu_temp().is_none()) {
            let why =
                t!("The PawnIO driver works, but it gives no temperature for this processor.");
            return Err(State::NoAnswer(why.into()));
        }
        Ok(pawn)
    }

    /// 0.1 °C. Waits at most 10 ms for other programs. `None` is unknown.
    pub fn cpu_temp(&mut self) -> Option<u32> {
        decode(self.register()?)
    }

    fn register(&self) -> Option<u32> {
        // SAFETY: the handle is ours. It is released by this thread, which waited for it.
        unsafe {
            let got = WaitForSingleObject(*self.turn, 10);
            // Abandoned: the program that had its turn ended. The turn is ours all the same.
            if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
                return None;
            }
        }
        let mut out = [0; 8];
        let len = control(*self.device, RUN, &REQUEST, &mut out);
        // SAFETY: as above.
        let _ = unsafe { ReleaseMutex(*self.turn) };
        (len.ok()? == out.len()).then(|| u64::from_le_bytes(out) as u32)
    }
}

/// The device of the driver. Not there: `ERROR_FILE_NOT_FOUND`.
pub(super) fn device() -> WinResult<Owned<HANDLE>> {
    // SAFETY: plain call; the handle is closed once.
    unsafe {
        let h = CreateFileW(
            DEVICE,
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )?;
        Ok(Owned::new(h))
    }
}

fn refused(e: &Error) -> State {
    let is = |w: WIN32_ERROR| e.code() == w.to_hresult();
    if is(ERROR_FILE_NOT_FOUND) || is(ERROR_PATH_NOT_FOUND) {
        State::NotInstalled
    } else if is(ERROR_ACCESS_DENIED) {
        State::NoAnswer(t!("Only an administrator may use the PawnIO driver.").into())
    } else {
        no_answer(t!("The PawnIO driver cannot be opened."), e)
    }
}

fn no_answer(what: &str, e: &Error) -> State {
    State::NoAnswer(format!("{what} {}", e.message()))
}

fn turn() -> WinResult<Owned<HANDLE>> {
    let sd = Sd::parse(TURN_SDDL).ok_or_else(Error::from_thread)?;
    // SAFETY: `sd` lives longer than the call; the handle is closed once.
    unsafe {
        let access = MUTEX_MODIFY_STATE.0 | SYNCHRONIZATION_SYNCHRONIZE.0;
        let h = CreateMutexExW(Some(&sd.attributes()), TURN, 0, access)?;
        Ok(Owned::new(h))
    }
}

/// Gives the driver our module, and nothing but our module.
fn load(device: HANDLE) -> Result<(), State> {
    if sha256(MODULE) != Some(MODULE_SHA256) {
        let why = t!("The file that reads the temperature is damaged. Install Task Control again.");
        return Err(State::NoAnswer(why.into()));
    }
    match control(device, LOAD, MODULE, &mut []) {
        Ok(_) => Ok(()),
        // The module looks at the processor itself.
        Err(e) if e.code() == ERROR_NOT_SUPPORTED.to_hresult() => Err(State::Unsupported),
        Err(e) => Err(no_answer(
            t!("The PawnIO driver refuses the module that reads the temperature."),
            &e,
        )),
    }
}

/// Returns the length of the answer.
fn control(device: HANDLE, code: u32, input: &[u8], out: &mut [u8]) -> WinResult<usize> {
    let mut len = 0;
    // SAFETY: both lengths are those of the slices.
    unsafe {
        DeviceIoControl(
            device,
            code,
            Some(input.as_ptr() as *const c_void),
            input.len() as u32,
            Some(out.as_mut_ptr() as *mut c_void),
            out.len() as u32,
            Some(&mut len),
            None,
        )?;
    }
    Ok(len as usize)
}

pub(super) fn sha256(b: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0; 32];
    // SAFETY: plain call.
    let e = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, b, &mut out) };
    e.is_ok().then_some(out)
}

/// AMD Ryzen, Threadripper and EPYC.
pub(crate) fn cpu_known() -> bool {
    let id = __cpuid(0);
    let vendor = [id.ebx, id.edx, id.ecx].map(u32::to_le_bytes).concat();
    vendor == b"AuthenticAMD" && matches!(family(__cpuid(1).eax), 0x17 | 0x19 | 0x1a)
}

fn family(eax: u32) -> u32 {
    let base = eax >> 8 & 0xf;
    if base == 0xf {
        base + (eax >> 20 & 0xff)
    } else {
        base
    }
}

/// 0.1 °C. `None`: never filled in, or not a temperature a running CPU can have.
// shortcut: the 1600X to 2700X and Threadripper 1000 and 2000 report 10 to 27 °C more than they
// have, by model. Take it off by CPU name if somebody uses one.
fn decode(register: u32) -> Option<u32> {
    const RANGE: u32 = 1 << 19;
    const TJ: u32 = 0b11 << 16;
    // Steps of 0.125 °C.
    let mut t = (register >> 21) as i32 * 5 / 4;
    if register & RANGE != 0 || register & TJ == TJ {
        t -= 490;
    }
    (register != 0 && (0..=1250).contains(&t)).then_some(t as u32)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::WAIT_TIMEOUT;

    #[test]
    fn register_to_temperature() {
        const RANGE: u32 = 1 << 19;
        let steps = |n: u32| n << 21;
        for (register, want) in [
            (steps(8), Some(10)),
            (steps(500), Some(625)),
            (steps(501), Some(626)),
            (steps(1000), Some(1250)),
            (steps(1001), None),
            (steps(2047), None),
            (steps(392) | RANGE, Some(0)),
            (steps(391) | RANGE, None),
            (steps(800) | RANGE, Some(510)),
            (steps(800) | 0b11 << 16, Some(510)),
            (steps(800) | RANGE | 0b11 << 16, Some(510)),
            // One of the two bits means nothing, and neither do the others.
            (steps(500) | 1 << 16, Some(625)),
            (steps(500) | 1 << 17, Some(625)),
            (steps(500) | 0x0010_ffff | 1 << 18, Some(625)),
            (0, None),
            (u32::MAX, None),
        ] {
            assert_eq!(decode(register), want, "{register:#x}");
        }
    }

    #[test]
    fn request_layout() {
        assert_eq!(&REQUEST[..14], b"ioctl_read_smn");
        assert!(REQUEST[14..32].iter().all(|&b| b == 0));
        assert_eq!(REQUEST[32..], [0, 0x98, 5, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn processor_families() {
        for (eax, want) in [
            (0x0080_0f82, 0x17), // Ryzen 2000
            (0x00a2_0f12, 0x19), // Ryzen 5000
            (0x00b4_0f40, 0x1a), // Ryzen 9000
            (0x000b_0671, 6),    // Intel
        ] {
            assert_eq!(family(eax), want);
        }
    }

    /// Git must not touch these files, and a new version needs a new hash here and in README.txt.
    #[test]
    fn module_is_the_known_one() {
        assert_eq!(MODULE.len(), 10_652);
        assert_eq!(sha256(MODULE), Some(MODULE_SHA256));
        let hex: String = MODULE_SHA256.iter().map(|b| format!("{b:02x}")).collect();
        assert!(include_str!("../../assets/pawnio/README.txt").contains(&hex));
        let mut changed = MODULE.to_vec();
        changed[5000] ^= 1;
        assert_ne!(sha256(&changed), Some(MODULE_SHA256));
    }

    #[test]
    fn failures_have_a_reason() {
        let state = |w: WIN32_ERROR| refused(&w.to_hresult().into());
        assert_eq!(state(ERROR_FILE_NOT_FOUND), State::NotInstalled);
        assert_eq!(state(ERROR_PATH_NOT_FOUND), State::NotInstalled);
        for e in [ERROR_ACCESS_DENIED, ERROR_NOT_SUPPORTED] {
            assert!(matches!(state(e), State::NoAnswer(why) if why.len() > 20));
        }
    }

    /// Two handles, as two programs would have: while one has its turn, the other waits.
    #[test]
    fn programs_take_turns() {
        let ours = turn().unwrap();
        // SAFETY: the handle is ours.
        let got = unsafe { WaitForSingleObject(*ours, 1000) };
        assert!([WAIT_OBJECT_0, WAIT_ABANDONED].contains(&got));
        let other = std::thread::spawn(|| {
            let theirs = turn().unwrap();
            // SAFETY: as above.
            unsafe { WaitForSingleObject(*theirs, 10) }
        });
        assert_eq!(other.join().unwrap(), WAIT_TIMEOUT);
        // SAFETY: this thread has the turn.
        unsafe { ReleaseMutex(*ours).unwrap() };
    }

    /// What the driver says to loading the module and to the request, for the output of the test
    /// that installs it.
    pub(in crate::sensors) fn answer() -> String {
        let device = device().unwrap();
        let loaded = load(*device);
        let mut out = [0; 8];
        let ran = control(*device, RUN, &REQUEST, &mut out);
        format!(
            "load {loaded:?}, run {ran:?} {:#x}",
            u64::from_le_bytes(out)
        )
    }

    /// For the user, as administrator, beside HWiNFO. Reads one register through the PawnIO that is
    /// installed, 60 times.
    #[test]
    #[ignore]
    fn pc_cpu_temp() {
        let pawn = Pawn::open().unwrap_or_else(|why| panic!("{why:?}"));
        let (mut times, mut missed) = (Vec::new(), 0);
        for i in 0..60 {
            let start = Instant::now();
            let raw = pawn.register();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            match raw.and_then(decode) {
                Some(t) => {
                    println!("{i:2}  {:.1} °C  {raw:x?}", t as f64 / 10.0);
                    assert!((200..=1000).contains(&t), "{t}");
                }
                None => {
                    println!("{i:2}  unknown  {raw:x?}");
                    missed += 1;
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        times.sort_by(f64::total_cmp);
        println!(
            "ms per read: middle {:.3}, longest {:.3}",
            times[30], times[59]
        );
        assert!(times[30] < 0.2);
        // Another program may have had its turn.
        assert!(missed <= 3, "{missed} readings are missing");
    }
}
