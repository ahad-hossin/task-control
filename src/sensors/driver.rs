//! Setting up and removing the PawnIO driver. P2.
//!
//! The driver is other people's work and other programs use it too. Two things say that a driver is
//! ours: the mark in the registry, written before anything is installed, and the name of the
//! device, which nobody else gives it. Whatever is not surely ours is left alone.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, Error, Owned, Result as WinResult, BOOL, GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Query_And_Remove_SubTreeW, DiUninstallDevice, SetupCopyOEMInfW, SetupDiCallClassInstaller,
    SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW,
    SetupDiSetDeviceRegistryPropertyW, SetupSetNonInteractiveMode, SetupUninstallOEMInfW,
    SetupVerifyInfFileW, UpdateDriverForPlugAndPlayDevicesW, CM_REMOVE_NO_RESTART,
    CM_REMOVE_UI_NOT_OK, CR_NO_SUCH_DEVNODE, CR_REMOVE_VETOED, CR_SUCCESS, DIF_REGISTERDEVICE,
    DIGCF_ALLCLASSES, HDEVINFO, INSTALLFLAG_NONINTERACTIVE, SETUP_DI_DEVICE_CREATION_FLAGS,
    SETUP_DI_REGISTRY_PROPERTY, SPDRP_DRIVER, SPDRP_HARDWAREID, SPOST_PATH, SP_COPY_REPLACEONLY,
    SP_DEVINFO_DATA, SP_INF_SIGNER_INFO_V2_W,
};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_MARKED_FOR_DELETE, E_FAIL, HANDLE, HWND,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
use windows::Win32::System::Services::{
    DeleteService, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
};

use super::pawnio::{self, State};
use crate::reg::{self, Root};
use crate::setup::STATE_KEY;
use crate::single::{self, wide};

const SYS: &[u8] = include_bytes!("../../assets/pawnio/PawnIO.sys");
const CAT: &[u8] = include_bytes!("../../assets/pawnio/PawnIO.cat");
const INF: &[u8] = include_bytes!("../../assets/pawnio/pawnio.inf");
const INF_NAME: &str = "pawnio.inf";
pub(crate) const FILES: [(&str, &[u8]); 3] =
    [("PawnIO.sys", SYS), ("PawnIO.cat", CAT), (INF_NAME, INF)];
/// Microsoft signs with this name what passed its hardware program.
const SIGNER: &str = "Microsoft Windows Hardware Compatibility Publisher"; // lang: no

const HARDWARE: &str = r"Root\PawnIO";
/// Other set-ups let Windows count: `ROOT\PAWNIO\0000`.
const DEVICE: &str = r"ROOT\PAWNIO\TASKCONTROL";
/// `SoftwareDevice`, as in the `.inf`.
const CLASS: GUID = GUID::from_u128(0x62f9c741_b25a_46ce_b54c_9bccce08b6f2);
const SERVICE: &str = r"SYSTEM\CurrentControlSet\Services\PawnIO";
/// Written by PawnIO's own set-up program.
const OFFICIAL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO";

/// 1: we set the driver up, or began to.
pub(crate) const MARK: &str = "Driver"; // lang: no
/// 1: Windows had this very driver package before, so it stays.
const KEEP: &str = "DriverPackageKeep";

type Done<T = ()> = Result<T, String>;

/// One at a time.
static ONE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Removal {
    Removed,
    /// Another program set it up, or it is not there: left alone.
    NotOurs,
    /// Another program has it open: left alone.
    InUse,
    AfterRestart,
}

/// Only after the user has said yes. The error says why in words; nothing is left behind then.
/// A driver that is there and works is used as it is.
pub fn install() -> Result<(), String> {
    install_with(&|_| Ok(()))
}

/// Close our own `Pawn` first, or it is `InUse`.
pub fn remove() -> Result<Removal, String> {
    let _one = ONE.lock().unwrap();
    remove_ours(&|| take_out(&Files::write()?))
}

fn remove_ours(take_out: &dyn Fn() -> Done<Removal>) -> Done<Removal> {
    match what_to_remove(&look()?) {
        ToRemove::Nothing => Ok(Removal::NotOurs),
        ToRemove::Mark => forget().map(|()| Removal::NotOurs),
        ToRemove::Driver => rights().and_then(|()| take_out()),
    }
}

/// For the time that `Pawn::open` works: which driver it is, and whether it goes when we go.
pub fn ready() -> State {
    let version = devices().ok().and_then(|all| {
        let key = all.into_iter().find_map(|d| d.driver)?;
        let key = format!(r"SYSTEM\CurrentControlSet\Control\Class\{key}");
        reg::text(Root::Machine, &key, "DriverVersion").ok()?
    });
    State::Ready {
        version: version.unwrap_or_default(),
        ours: look().is_ok_and(|f| what_to_remove(&f) == ToRemove::Driver),
    }
}

// ----- Whose is it? -----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Service {
    None,
    /// Made by Windows from a driver package, as ours is.
    Package,
    /// Made by a program itself.
    Other,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Found {
    mark: bool,
    official: bool,
    /// Devices of this driver: ours, and of anybody else.
    mine: bool,
    others: bool,
    service: Service,
}

impl Found {
    /// Somebody else has set it up as well, before us or since.
    fn foreign(&self) -> bool {
        self.official || self.others || self.service == Service::Other
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ToRemove {
    Nothing,
    /// Another program counts on the driver now: only forget that it was ours.
    Mark,
    /// Ours, or what is left of it.
    Driver,
}

fn what_to_remove(f: &Found) -> ToRemove {
    match (f.mark, f.foreign()) {
        (false, _) => ToRemove::Nothing,
        (true, true) => ToRemove::Mark,
        (true, false) => ToRemove::Driver,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ToInstall {
    /// It is there and works.
    Nothing,
    /// Something of another program is there and does not work.
    Refuse,
    /// Take out what is left of ours, then install.
    Again,
    Install,
}

fn what_to_install(f: &Found, works: bool) -> ToInstall {
    let there = f.official || f.mine || f.others || f.service != Service::None;
    match (works, what_to_remove(f)) {
        (true, _) => ToInstall::Nothing,
        (false, ToRemove::Driver) => ToInstall::Again,
        (false, _) if there => ToInstall::Refuse,
        // The mark alone, with nothing behind it, cannot be here: that is `Driver`.
        (false, _) => ToInstall::Install,
    }
}

/// The first step of everything that changes something.
fn look() -> Done<Found> {
    // Never a window, whatever Windows wants to ask: then the call fails.
    // SAFETY: plain call.
    let _ = unsafe { SetupSetNonInteractiveMode(true) };
    let failed = |e| {
        tf!(
            "Windows does not say which drivers are installed. {why}",
            why = plain(&e)
        )
    };
    let number = |name| reg::number(Root::Machine, STATE_KEY, name).map_err(failed);
    let all = devices().map_err(failed)?;
    let mine = |d: &Device| d.id.eq_ignore_ascii_case(DEVICE);
    let path = reg::text(Root::Machine, SERVICE, "ImagePath").map_err(failed)?;
    Ok(Found {
        mark: number(MARK)? == Some(1),
        official: reg::exists(Root::Machine, OFFICIAL).map_err(failed)?,
        mine: all.iter().any(mine),
        others: !all.iter().all(mine),
        service: match path {
            None => Service::None,
            Some(p) if p.to_lowercase().contains(r"\filerepository\pawnio.inf_") => {
                Service::Package
            }
            Some(_) => Service::Other,
        },
    })
}

fn forget() -> Done {
    for name in [KEEP, MARK] {
        reg::delete_value(Root::Machine, STATE_KEY, name).map_err(|e| {
            tf!(
                "The note about the driver could not be deleted. {why}",
                why = plain(&e)
            )
        })?;
    }
    Ok(())
}

fn rights() -> Done {
    if single::is_elevated() {
        Ok(())
    } else {
        Err(t!("Only an administrator can install or remove a driver.").into())
    }
}

// ----- Install -----

/// `at` is asked after each step. Tests let it fail.
fn install_with(at: &dyn Fn(char) -> Done) -> Done {
    let _one = ONE.lock().unwrap();
    rights()?;
    let todo = what_to_install(&look()?, pawnio::device().is_ok());
    if todo == ToInstall::Nothing {
        return Ok(());
    }
    if todo == ToInstall::Refuse {
        return Err(t!("Another program has installed PawnIO, but it does not run. Restart the PC, or install PawnIO again with that program.").into());
    }
    let files = Files::write()?;
    signed(&files)?;
    if todo == ToInstall::Again {
        match take_out(&files)? {
            Removal::Removed => {}
            Removal::InUse => return Err(t!("Another program is using the driver.").into()),
            _ => return Err(t!("Restart the PC, then try again.").into()),
        }
    }
    let had = package(&files)?.is_some();
    at('a')?;
    if let Err(e) = note(had) {
        let _ = forget();
        return Err(tf!(
            "The registry cannot be written, so nothing was installed. {why}",
            why = plain(&e)
        ));
    }
    let Err(why) = steps(&files, at) else {
        return Ok(());
    };
    Err(match remove_ours(&|| take_out(&files)) {
        Ok(Removal::Removed) => format!("{why} {}", t!("Nothing was installed.")),
        Ok(Removal::AfterRestart) => {
            format!("{why} {}", t!("Restart the PC to remove what is left."))
        }
        Ok(_) => format!(
            "{why} {}",
            t!("The driver stays, because another program uses it.")
        ),
        Err(e) => format!("{why} {} {e}", t!("Something is left of the driver.")),
    })
}

/// Before the driver: if we end in between, the next call knows whose the rest is.
fn note(had: bool) -> WinResult<()> {
    reg::create(Root::Machine, STATE_KEY, false)?;
    reg::set_number(Root::Machine, STATE_KEY, KEEP, had as u32)?;
    reg::set_number(Root::Machine, STATE_KEY, MARK, 1)
}

fn steps(files: &Files, at: &dyn Fn(char) -> Done) -> Done {
    at('b')?;

    register().map_err(|e| tf!("Windows did not add the device. {why}", why = plain(&e)))?;
    at('c')?;

    let mut restart = BOOL::default();
    let (inf, hardware) = (wide(files.inf()), wide(HARDWARE));
    // SAFETY: both texts end with NUL.
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            None,
            PCWSTR(hardware.as_ptr()),
            PCWSTR(inf.as_ptr()),
            INSTALLFLAG_NONINTERACTIVE,
            Some(&mut restart),
        )
    }
    .map_err(|e| tf!("Windows did not install the driver. {why}", why = plain(&e)))?;
    at('d')?;

    // The device starts by itself, a moment later.
    let since = Instant::now();
    while let Err(e) = pawnio::device() {
        if restart.as_bool() || since.elapsed() > Duration::from_secs(5) {
            return Err(tf!(
                "The driver was installed but does not run. {why}",
                why = plain(&e)
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    at('e')
}

/// The device without its driver.
fn register() -> WinResult<()> {
    let (id, hardware) = (wide(DEVICE), wide(HARDWARE));
    // A list of texts: ends with one more NUL.
    let list: Vec<u8> = hardware
        .iter()
        .chain(&[0])
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let mut dev = dev_info();
    // SAFETY: `id` ends with NUL, and `dev` belongs to `set`, which is freed at the end.
    unsafe {
        let set = Owned::new(SetupDiCreateDeviceInfoList(Some(&CLASS), None)?);
        SetupDiCreateDeviceInfoW(
            *set,
            PCWSTR(id.as_ptr()),
            &CLASS,
            w!("PawnIO"),
            None,
            SETUP_DI_DEVICE_CREATION_FLAGS(0),
            Some(&mut dev),
        )?;
        SetupDiSetDeviceRegistryPropertyW(*set, &mut dev, SPDRP_HARDWAREID, Some(&list))?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, *set, Some(&dev))
    }
}

/// Windows checks this again when it installs the driver, and each time it loads it. Asked before,
/// a blocked signature is known before anything is changed.
fn signed(files: &Files) -> Done {
    let inf = wide(files.inf());
    let mut by = SP_INF_SIGNER_INFO_V2_W {
        cbSize: size_of::<SP_INF_SIGNER_INFO_V2_W>() as u32,
        ..Default::default()
    };
    // SAFETY: `inf` ends with NUL, and `by` has its size.
    unsafe { SetupVerifyInfFileW(PCWSTR(inf.as_ptr()), None, &mut by).ok() }.map_err(|e| {
        tf!(
            "Windows does not accept the signature of the driver. {why}",
            why = plain(&e)
        )
    })?;
    if until_nul(&by.DigitalSigner) != SIGNER {
        return Err(t!("The driver is not signed by Microsoft.").into());
    }
    Ok(())
}

// ----- Remove -----

/// Ours, or what is left of it. The mark goes last, so a failure can be tried again.
fn take_out(files: &Files) -> Done<Removal> {
    let restart = match drop_device()? {
        Removal::InUse => return Ok(Removal::InUse),
        r => r == Removal::AfterRestart,
    };
    let rest = || {
        let keep = reg::number(Root::Machine, STATE_KEY, KEEP);
        if keep.map_err(|e| plain(&e))? != Some(1) {
            drop_package(files)?;
        }
        drop_service()?;
        forget()
    };
    match rest() {
        Ok(()) if !restart => Ok(Removal::Removed),
        Err(e) if !restart => Err(e),
        // The mark is still there after a failure, so the rest goes next time.
        _ => Ok(Removal::AfterRestart),
    }
}

/// `Removed`, `InUse` with nothing changed, or `AfterRestart`.
fn drop_device() -> Done<Removal> {
    let failed = |e: &Error| tf!("Windows did not remove the device. {why}", why = plain(e));
    let mut restart = BOOL::default();
    let gone = each_device(|set, dev, d| {
        if !d.id.eq_ignore_ascii_case(DEVICE) {
            return Ok(Removal::Removed);
        }
        // SAFETY: `dev` belongs to `set`.
        unsafe {
            // Asks first. `DiUninstallDevice` would not ask, but remove it at the next restart.
            let flags = CM_REMOVE_UI_NOT_OK | CM_REMOVE_NO_RESTART;
            match CM_Query_And_Remove_SubTreeW(dev.DevInst, None, None, flags) {
                // No such node: it is not started, only registered.
                CR_SUCCESS | CR_NO_SUCH_DEVNODE => {}
                CR_REMOVE_VETOED => return Ok(Removal::InUse),
                e => return Err(Error::new(E_FAIL, tf!("Error {code}.", code = e.0))),
            }
            DiUninstallDevice(HWND::default(), set, dev, 0, Some(&mut restart))?;
        }
        Ok(Removal::Removed)
    })
    .map_err(|e| failed(&e))?;
    if gone.contains(&Removal::InUse) {
        Ok(Removal::InUse)
    } else if restart.as_bool() {
        Ok(Removal::AfterRestart)
    } else {
        Ok(Removal::Removed)
    }
}

/// The name that Windows gave to a package with exactly our files, such as `oem12.inf`.
fn package(files: &Files) -> Done<Option<String>> {
    let (inf, dir) = (wide(files.inf()), wide(&files.dir));
    let mut path = [0u16; 260];
    let mut name = PWSTR::null();
    // SAFETY: the texts end with NUL. `name` points into `path`.
    unsafe {
        // Changes nothing: only for a file that is there already.
        let found = SetupCopyOEMInfW(
            PCWSTR(inf.as_ptr()),
            PCWSTR(dir.as_ptr()),
            SPOST_PATH,
            SP_COPY_REPLACEONLY,
            Some(&mut path),
            None,
            Some(&mut name),
        );
        match found {
            Ok(()) if !name.is_null() => Ok(Some(String::from_utf16_lossy(name.as_wide()))),
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(None),
            Ok(()) => Err(t!("Windows does not name the driver package.").into()),
            Err(e) => Err(tf!(
                "Windows does not say if it has the driver. {why}",
                why = plain(&e)
            )),
        }
    }
}

fn drop_package(files: &Files) -> Done {
    let Some(name) = package(files)? else {
        return Ok(());
    };
    let name = wide(name);
    // Without force: Windows refuses if any device uses it.
    // SAFETY: `name` ends with NUL.
    unsafe { SetupUninstallOEMInfW(PCWSTR(name.as_ptr()), 0, None).ok() }.map_err(|e| {
        tf!(
            "Windows did not remove the driver package. {why}",
            why = plain(&e)
        )
    })
}

/// Some versions of Windows leave it when the package goes.
fn drop_service() -> Done {
    // DELETE, one of the standard rights.
    const DELETE: u32 = 0x1_0000;
    // SAFETY: the handles are closed once.
    let done = unsafe {
        OpenSCManagerW(None, None, SC_MANAGER_CONNECT).and_then(|m| {
            let m = Owned::new(m);
            let s = Owned::new(OpenServiceW(*m, w!("PawnIO"), DELETE)?);
            DeleteService(*s)
        })
    };
    match done {
        Err(e)
            if e.code() != ERROR_SERVICE_DOES_NOT_EXIST.to_hresult()
                && e.code() != ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult() =>
        {
            Err(tf!(
                "Windows did not remove the service of the driver. {why}",
                why = plain(&e)
            ))
        }
        _ => Ok(()),
    }
}

// ----- Files -----

/// Our three files in a folder that only administrators can use. While this lives, nobody can
/// change, replace or delete them, nor the folder. Gone afterwards.
struct Files {
    dir: PathBuf,
    /// In the order in which they are closed: files, folder, data folder.
    open: Vec<File>,
    folders: Vec<Owned<HANDLE>>,
}

impl Files {
    fn write() -> Done<Files> {
        Files::write_in(Path::new(single::DATA_DIR))
    }

    fn write_in(data: &Path) -> Done<Files> {
        let dir = data.join("driver");
        let open = |d: &Path| {
            single::private_folder(d).map_err(|why| {
                tf!(
                    "The folder {folder} is not safe for a driver, because it is a link or others may write to it ({why}).",
                    folder = d.display(),
                    why = format!("{why:?}")
                )
            })
        };
        let data = open(data)?;
        let folder = open(&dir).map_err(|e| format!("{e} {}", t!("Delete it and try again.")))?;
        Files::write_to(dir, vec![folder, data])
    }

    fn write_to(dir: PathBuf, folders: Vec<Owned<HANDLE>>) -> Done<Files> {
        let mut files = Files {
            dir,
            open: Vec::new(),
            folders,
        };
        let failed = |e| tf!("The driver files could not be written. {why}", why = e);
        files.delete().map_err(failed)?; // from a run that was cut off
        for (name, bytes) in FILES {
            let file = files.put(name, bytes).map_err(failed)?;
            files.open.push(file);
        }
        Ok(files)
    }

    /// The returned handle lets others read and nothing else, so what was compared stays.
    fn put(&self, name: &str, bytes: &[u8]) -> std::io::Result<File> {
        let path = self.dir.join(name);
        let mut new = OpenOptions::new();
        // Never into a file or a link that is there.
        let mut f = new.write(true).create_new(true).share_mode(0).open(&path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f); // the handle that may write would keep Windows from reading
        let mut f = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&path)?;
        let mut back = Vec::with_capacity(bytes.len() + 1);
        (&mut f)
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut back)?;
        if back != bytes {
            return Err(std::io::Error::other(t!(
                "They were changed by another program."
            )));
        }
        Ok(f)
    }

    fn inf(&self) -> PathBuf {
        self.dir.join(INF_NAME)
    }

    fn delete(&self) -> std::io::Result<()> {
        for (name, _) in FILES {
            match fs::remove_file(self.dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.open.clear();
        let _ = self.delete();
        if !self.folders.is_empty() {
            drop(self.folders.remove(0));
        }
        let _ = fs::remove_dir(&self.dir); // stays if there is something else in it
    }
}

// ----- Devices -----

struct Device {
    /// Such as `ROOT\PAWNIO\0000`.
    id: String,
    /// Its key below `Control\Class`, once it has a driver.
    driver: Option<String>,
}

fn dev_info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}

fn devices() -> WinResult<Vec<Device>> {
    each_device(|_, _, d| Ok(d))
}

/// Every device of this driver, also those that do not run.
fn each_device<T>(
    mut f: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA, Device) -> WinResult<T>,
) -> WinResult<Vec<T>> {
    let mut all = Vec::new();
    // SAFETY: `dev` belongs to `set`, which is freed at the end.
    unsafe {
        let set = Owned::new(SetupDiGetClassDevsW(
            None,
            w!("ROOT"),
            None,
            DIGCF_ALLCLASSES,
        )?);
        for i in 0.. {
            let mut dev = dev_info();
            match SetupDiEnumDeviceInfo(*set, i, &mut dev) {
                Err(e) if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
                r => r?,
            }
            let hardware = property(*set, &dev, SPDRP_HARDWAREID);
            if !hardware.iter().any(|h| h.eq_ignore_ascii_case(HARDWARE)) {
                continue;
            }
            let mut id = [0u16; 260]; // Windows allows 200
            SetupDiGetDeviceInstanceIdW(*set, &dev, Some(&mut id), None)?;
            let d = Device {
                id: until_nul(&id),
                driver: property(*set, &dev, SPDRP_DRIVER).into_iter().next(),
            };
            all.push(f(*set, &dev, d)?);
        }
    }
    Ok(all)
}

/// The texts of a property. Empty if it has none, or one longer than any of this driver's.
unsafe fn property(
    set: HDEVINFO,
    dev: &SP_DEVINFO_DATA,
    which: SETUP_DI_REGISTRY_PROPERTY,
) -> Vec<String> {
    let mut buf = [0u8; 2048];
    if SetupDiGetDeviceRegistryPropertyW(set, dev, which, None, Some(&mut buf), None).is_err() {
        return Vec::new();
    }
    let units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let texts = units.split(|&u| u == 0).take_while(|t| !t.is_empty());
    texts.map(String::from_utf16_lossy).collect()
}

fn until_nul(u: &[u16]) -> String {
    String::from_utf16_lossy(u.split(|&u| u == 0).next().unwrap_or_default())
}

/// Windows has no words for many errors of its device set-up.
fn plain(e: &Error) -> String {
    let text = e.message();
    if text.trim().is_empty() {
        tf!("Error {code}.", code = format!("0x{:08X}", e.code().0))
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible,
    };

    fn every_state() -> Vec<Found> {
        let mut all = Vec::new();
        for bits in 0..16 {
            for service in [Service::None, Service::Package, Service::Other] {
                all.push(Found {
                    mark: bits & 1 != 0,
                    official: bits & 2 != 0,
                    mine: bits & 4 != 0,
                    others: bits & 8 != 0,
                    service,
                });
            }
        }
        all
    }

    #[test]
    fn removes_only_what_is_surely_ours() {
        for f in every_state() {
            let somebody = f.official || f.others || f.service == Service::Other;
            let want = if !f.mark {
                ToRemove::Nothing
            } else if somebody {
                ToRemove::Mark
            } else {
                ToRemove::Driver
            };
            assert_eq!(what_to_remove(&f), want, "{f:?}");
        }
    }

    #[test]
    fn installs_only_where_nobody_else_did() {
        let nothing = Found {
            mark: false,
            official: false,
            mine: false,
            others: false,
            service: Service::None,
        };
        assert_eq!(what_to_install(&nothing, false), ToInstall::Install);
        for f in every_state() {
            assert_eq!(what_to_install(&f, true), ToInstall::Nothing, "{f:?}");
            let got = what_to_install(&f, false);
            match got {
                ToInstall::Nothing => panic!("{f:?} does not work"),
                ToInstall::Again => assert_eq!(what_to_remove(&f), ToRemove::Driver, "{f:?}"),
                ToInstall::Install => assert!(f == nothing, "{f:?}"),
                ToInstall::Refuse => assert!(f != nothing && (f.foreign() || !f.mark), "{f:?}"),
            }
        }
    }

    /// Git must not touch these files, and new ones need new hashes in README.txt.
    #[test]
    fn files_are_the_known_ones() {
        let readme = include_str!("../../assets/pawnio/README.txt");
        for (name, bytes) in FILES {
            let hash = pawnio::sha256(bytes).unwrap();
            let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
            let line = readme.lines().find(|l| l.contains(&hex));
            assert!(
                line.is_some_and(|l| l.trim_start().starts_with(name)),
                "{name} {hex}"
            );
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taskcontrol-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Made like any folder of a normal program: no driver file ever gets into it.
    #[test]
    fn ordinary_folder_is_refused() {
        let data = temp("driver-ordinary");
        let why = Files::write_in(&data).err().unwrap();
        assert!(why.contains("not safe"), "{why}");
        assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
        fs::remove_dir(&data).unwrap();
    }

    /// The data folder is right, and `driver` was made by somebody else.
    #[test]
    #[ignore]
    fn admin_folder_with_other_rights_is_refused() {
        if !single::is_elevated() {
            println!("admin_folder_with_other_rights_is_refused skipped: needs admin");
            return;
        }
        let top = temp("driver-rights");
        let (data, other) = (top.join("data"), top.join("other"));
        let dir = data.join("driver");
        let held = single::private_folder(&data).unwrap();
        fs::create_dir(&other).unwrap();
        let refused = |what: &str| {
            let why = Files::write_in(&data).err().unwrap();
            println!("{what}: {why}");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "{what}");
            fs::remove_dir(&dir).unwrap();
        };
        // Users may write; administrators alone, but owned by nobody we trust to keep it so.
        for sddl in [
            "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FA;;;BU)",
            "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)",
            "O:BUD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)",
        ] {
            // Another owner needs a privilege that an administrator may not have switched on.
            if single::open_folder(&dir, sddl).is_ok() {
                refused(sddl);
            } else {
                println!("{sddl}: could not be made here");
            }
        }
        fs::create_dir(&dir).unwrap();
        refused("rights from above");
        let link = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&dir, &other])
            .stdout(Stdio::null())
            .status();
        assert!(link.unwrap().success());
        refused("link");
        assert_eq!(Files::write_in(&data).map(drop), Ok(()));
        assert!(!dir.exists());
        drop(held);
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn files_are_held_and_deleted() {
        let dir = temp("driver-files");
        fs::write(dir.join("PawnIO.sys"), "from a run that was cut off").unwrap();
        let files = Files::write_to(dir.clone(), Vec::new()).unwrap();
        for (name, bytes) in FILES {
            let path = dir.join(name);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(fs::write(&path, "x").is_err(), "{name}");
            assert!(fs::remove_file(&path).is_err(), "{name}");
            assert!(fs::rename(&path, dir.join("x")).is_err(), "{name}");
        }
        drop(files);
        assert!(!dir.exists());
    }

    /// Needs no rights and only writes to the temp folder. It is here because the first signature
    /// check opens 140 handles for good, and the tests for leaks run beside the normal ones.
    #[test]
    #[ignore]
    fn admin_signature_is_checked() {
        let files = Files::write_to(temp("driver-signed"), Vec::new()).unwrap();
        assert_eq!(signed(&files), Ok(()));
        drop(files);

        let dir = temp("driver-changed");
        let files = Files {
            dir: dir.clone(),
            open: Vec::new(),
            folders: Vec::new(),
        };
        fs::write(dir.join("PawnIO.cat"), CAT).unwrap();
        let mut inf = INF.to_vec();
        inf.extend(b"; more\r\n");
        fs::write(files.inf(), inf).unwrap();
        let why = signed(&files).unwrap_err();
        assert!(why.len() > 60, "{why}");
    }

    /// Whatever is on this PC: looking changes nothing and gives an answer.
    #[test]
    fn looks_without_rights() {
        let f = look().unwrap();
        let all = devices().unwrap();
        assert_eq!(f.mine || f.others, !all.is_empty());
        if let Some(d) = all.iter().find(|d| d.driver.is_some()) {
            assert!(d.id.starts_with(r"ROOT\"), "{}", d.id);
            let State::Ready { version, .. } = ready() else {
                panic!()
            };
            assert!(
                version.starts_with(|c: char| c.is_ascii_digit()),
                "{version}"
            );
        }
    }

    const NOTHING: Found = Found {
        mark: false,
        official: false,
        mine: false,
        others: false,
        service: Service::None,
    };

    /// The driver package is gone too, and so are our own files.
    fn nothing_left(what: &str) {
        // Windows deletes the service when its last handle is closed.
        for _ in 0..50 {
            if look().unwrap() == NOTHING {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(look().unwrap(), NOTHING, "{what}");
        assert!(pawnio::device().is_err(), "{what}");
        assert_eq!(package(&Files::write().unwrap()), Ok(None), "{what}");
        assert!(
            !Path::new(single::DATA_DIR).join("driver").exists(),
            "{what}"
        );
    }

    /// Title and class of every window that can be seen.
    fn windows_now() -> Vec<String> {
        unsafe extern "system" fn add(w: HWND, all: LPARAM) -> BOOL {
            let (mut title, mut class) = ([0u16; 200], [0u16; 200]);
            if IsWindowVisible(w).as_bool() {
                GetWindowTextW(w, &mut title);
                GetClassNameW(w, &mut class);
                let all = &mut *(all.0 as *mut Vec<String>);
                all.push(format!("{} [{}]", until_nul(&title), until_nul(&class)));
            }
            true.into()
        }
        let mut all: Vec<String> = Vec::new();
        // SAFETY: `all` lives longer than the call.
        let _ = unsafe { EnumWindows(Some(add), LPARAM(&mut all as *mut _ as isize)) };
        all
    }

    const HOLD: &str = "TASKCONTROL_DRIVER_TEST_HOLD";

    /// Not a test of its own: the other program that has the driver open.
    #[test]
    #[ignore]
    fn child_holds_the_driver() {
        if std::env::var_os(HOLD).is_none() {
            return;
        }
        let _device = pawnio::device().unwrap();
        println!("\nholding");
        let _ = std::io::stdin().read_line(&mut String::new());
    }

    /// Really installs the driver, so in CI only. Never where a PawnIO is.
    #[test]
    #[ignore]
    fn admin_driver_round_trip() {
        if std::env::var_os("GITHUB_ACTIONS").is_none() || !single::is_elevated() {
            println!("admin_driver_round_trip skipped: only for a machine that is thrown away");
            return;
        }
        let found = look().unwrap();
        if found != NOTHING || pawnio::device().is_ok() {
            println!("admin_driver_round_trip skipped: a PawnIO is here, {found:?}");
            return;
        }
        nothing_left("before");
        assert_eq!(remove(), Ok(Removal::NotOurs));

        let before = windows_now();
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let watch = s.spawn(|| {
                let mut new = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let now = windows_now().into_iter();
                    new.extend(now.filter(|w| !before.contains(w)));
                    std::thread::sleep(Duration::from_millis(20));
                }
                new.sort();
                new.dedup();
                new
            });
            let start = Instant::now();
            let done = install();
            println!(
                "install: {done:?} in {:.1} s",
                start.elapsed().as_secs_f64()
            );
            stop.store(true, Ordering::Relaxed);
            println!(
                "windows before: {before:?}, new while installing: {:?}",
                watch.join()
            );
            done.unwrap();
        });
        let ours = Found {
            mark: true,
            mine: true,
            service: Service::Package,
            ..NOTHING
        };
        assert_eq!(look().unwrap(), ours);
        println!("state: {:?}", ready());
        println!(
            "CPU temperature here: {:?}",
            pawnio::Pawn::open().map(|mut p| p.cpu_temp())
        );
        println!("register here: {}", pawnio::tests::answer());
        assert_eq!(install(), Ok(()));
        assert_eq!(look().unwrap(), ours);
        assert_eq!(devices().unwrap().len(), 1);

        // Another program has it open.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sensors::driver::tests::child_holds_the_driver"])
            .args(["--ignored", "--nocapture"])
            .env(HOLD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(out.any(|l| l.unwrap() == "holding"));
        let used = remove();
        println!(
            "remove while another program has it open: {used:?}, {:?}",
            look()
        );
        let works = pawnio::device().is_ok();
        println!("the driver works afterwards: {works}");
        assert_eq!(child.try_wait().unwrap(), None); // it had it open all the time
        drop(child.stdin.take());
        out.for_each(drop);
        child.wait().unwrap();
        assert_eq!(used, Ok(Removal::InUse));
        assert!(works);
        assert_eq!(look().unwrap(), ours);

        let start = Instant::now();
        assert_eq!(remove(), Ok(Removal::Removed));
        println!("remove: {:.1} s", start.elapsed().as_secs_f64());
        nothing_left("after remove");
        assert_eq!(remove(), Ok(Removal::NotOurs));

        // An error after each step leaves nothing.
        for step in ['a', 'b', 'c', 'd', 'e'] {
            let done = install_with(&|at| {
                if at == step {
                    Err("Planted.".into())
                } else {
                    Ok(())
                }
            });
            println!("error after step {step}: {done:?}");
            assert!(done.is_err());
            nothing_left(&format!("step {step}"));
        }

        // Ended after the device was added, and after the driver came: the next call cleans up.
        for with_driver in [false, true] {
            if with_driver {
                install().unwrap();
            } else {
                note(false).unwrap();
                register().unwrap();
                assert_eq!(what_to_install(&look().unwrap(), false), ToInstall::Again);
                install().unwrap();
            }
            assert_eq!(look().unwrap(), ours);
            assert_eq!(remove(), Ok(Removal::Removed));
            nothing_left("after an end in between");
        }
        // Both have the names of the tests.
        fs::remove_dir(single::DATA_DIR).unwrap();
        reg::delete_key(Root::Machine, STATE_KEY).unwrap();
        println!("admin_driver_round_trip done");
    }
}
