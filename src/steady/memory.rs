//! Our own memory while the PC runs out of it.
//!
//! Windows takes the pages of a program that rests first, and that is what we do until we are
//! needed. Then each of them has to come back from a disk that everybody waits for. So while memory
//! is short, and only then, what we have stays in place, and a small reserve is set aside: when an
//! allocation fails, the reserve is given back and the allocation is tried again.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering::AcqRel, Ordering::Acquire};
use std::time::Duration;

use windows::core::w;
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    SetProcessWorkingSetSizeEx, VirtualAlloc, VirtualFree, VirtualQuery, MEMORY_BASIC_INFORMATION,
    MEM_COMMIT, MEM_IMAGE, MEM_PRIVATE, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_NOACCESS,
    PAGE_READWRITE, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_DISABLE,
    QUOTA_LIMITS_HARDWS_MIN_ENABLE,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;

const MB: usize = 1 << 20;
/// Enough for the solid window in its usual size, which is the one that opens then.
const RESERVE: usize = 32 * MB;
/// Least and most that stays in place.
const KEEP: (usize, usize) = (24 * MB, 64 * MB);
/// What Windows gives every program at first.
const USUAL: (usize, usize) = (200 << 10, 1380 << 10);

/// The heap of the program. It differs from the usual one only when that has nothing left.
///
/// Without it Rust ends the program at the first allocation that fails, in a way that neither the
/// panic hook nor the filter for exceptions sees: no line in the log and no new start.
struct Heap;

#[global_allocator]
static HEAP: Heap = Heap;

// SAFETY: every call goes to `System` with the same arguments; what fails has changed nothing and
// may be tried again.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        match p.is_null() {
            false => p,
            true => again(l.size(), || System.alloc(l)),
        }
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(l);
        match p.is_null() {
            false => p,
            true => again(l.size(), || System.alloc_zeroed(l)),
        }
    }

    unsafe fn realloc(&self, old: *mut u8, l: Layout, size: usize) -> *mut u8 {
        let p = System.realloc(old, l, size);
        match p.is_null() {
            false => p,
            true => again(size, || System.realloc(old, l, size)),
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l);
    }
}

/// Up to a second: Windows makes the page file larger meanwhile, or another program gives up.
#[cold]
fn again(size: usize, get: impl Fn() -> *mut u8) -> *mut u8 {
    free_reserve();
    for _ in 0..20 {
        let p = get();
        if !p.is_null() {
            return p;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The caller ends the program now.
    crate::app::out_of_memory(size);
    null_mut()
}

static SPARE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Promised by Windows but never touched, so it takes no memory from anybody.
fn take_reserve() {
    if !SPARE.load(Acquire).is_null() {
        return;
    }
    // SAFETY: a new range, freed only by `free_reserve`.
    let p = unsafe { VirtualAlloc(None, RESERVE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    let old = SPARE.swap(p, AcqRel);
    free(old);
}

/// Gives it back, for whoever needs memory now.
pub fn free_reserve() {
    free(SPARE.swap(null_mut(), AcqRel));
}

fn free(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: from `take_reserve`, and whoever swapped it out is the only one that has it.
        let _ = unsafe { VirtualFree(p, 0, MEM_RELEASE) };
    }
}

/// Keeps what we have in place, or lets Windows take it again.
pub fn keep(on: bool) {
    static ON: AtomicBool = AtomicBool::new(false);
    if on {
        take_reserve(); // again, if it was used up
    }
    if ON.swap(on, AcqRel) == on {
        return;
    }
    // SAFETY: plain calls on our own process; the struct knows its size.
    unsafe {
        let me = GetCurrentProcess();
        if !on {
            let how = QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE;
            let _ = SetProcessWorkingSetSizeEx(me, USUAL.0, USUAL.1, how);
            return free_reserve();
        }
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let _ = K32GetProcessMemoryInfo(me, &mut m, size);
        let least = m.WorkingSetSize.clamp(KEEP.0, KEEP.1);
        let how = QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE;
        let _ = SetProcessWorkingSetSizeEx(me, least, least * 4, how);
    }
    touch(KEEP.1);
}

/// Has what the window and "End" need read back into memory: everything of our own, the program and
/// what draws. At most `most` bytes. Returns how many it was.
fn touch(most: usize) -> usize {
    let mut into = vec![0u8; 64 << 10];
    let (mut at, mut done) = (0usize, 0);
    let spare = SPARE.load(Acquire);
    // SAFETY: plain calls. Memory is read through Windows, which reports a page that has gone
    // meanwhile instead of failing on it.
    unsafe {
        let me = GetCurrentProcess();
        let ours = [None, Some(w!("d2d1.dll")), Some(w!("dwrite.dll"))]
            .map(|name| GetModuleHandleW(name.unwrap_or_default()).map_or(null_mut(), |m| m.0));
        let mut r = MEMORY_BASIC_INFORMATION::default();
        while done < most && VirtualQuery(Some(at as _), &mut r, size_of_val(&r)) != 0 {
            at = r.BaseAddress as usize + r.RegionSize;
            let image = r.Type == MEM_IMAGE && ours.contains(&r.AllocationBase);
            let closed = r.Protect.0 & (PAGE_GUARD.0 | PAGE_NOACCESS.0) != 0;
            let mine = r.Type == MEM_PRIVATE && r.AllocationBase != spare;
            if r.State != MEM_COMMIT || closed || !(image || mine) {
                continue;
            }
            for part in (0..r.RegionSize).step_by(into.len()) {
                let n = into.len().min(r.RegionSize - part);
                let from = r.BaseAddress.byte_add(part);
                let _ = ReadProcessMemory(me, from, into.as_mut_ptr().cast(), n, None);
                done += n;
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_NOGPFAULTERRORBOX};
    use windows::Win32::System::Memory::GetProcessWorkingSetSizeEx;

    #[test]
    fn a_failed_allocation_gets_the_reserve_and_more_tries() {
        let left = Cell::new(3);
        let byte = std::ptr::dangling_mut::<u8>();
        let p = again(1, || {
            left.set(left.get() - 1);
            if left.get() > 0 {
                null_mut()
            } else {
                byte
            }
        });
        assert_eq!((p, left.get()), (byte, 0));
    }

    /// Puts this process under a limit of its own: beyond it nothing can be had, as on a full PC.
    fn limit(bytes: usize) {
        windows::core::link!("kernel32.dll" "system" fn CreateJobObjectW(sa: *const c_void,
            name: *const u16) -> HANDLE);
        windows::core::link!("kernel32.dll" "system" fn SetInformationJobObject(job: HANDLE,
            what: i32, info: *const c_void, len: u32) -> i32);
        windows::core::link!("kernel32.dll" "system" fn AssignProcessToJobObject(job: HANDLE,
            process: HANDLE) -> i32);
        // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`: 144 bytes, flags at 16, memory per process at 112.
        let mut info = [0u64; 18];
        (info[2], info[14]) = (0x100, bytes as u64);
        unsafe {
            let job = CreateJobObjectW(null_mut(), null_mut());
            assert_ne!(
                SetInformationJobObject(job, 9, info.as_ptr().cast(), 144),
                0
            );
            assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
        }
    }

    #[test]
    #[ignore = "only as the child of the next test"]
    fn full() {
        let Some(dir) = std::env::var_os("TC_FULL") else {
            return;
        };
        crate::app::log_crashes(dir.as_ref());
        // It ends in a crash, of which Windows would keep a dump on drive C each time.
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
        limit(200 * MB);
        keep(true);
        assert!(!SPARE.load(Acquire).is_null());
        let (mut least, mut most, mut how) = (0, 0, 0);
        let me = unsafe { GetCurrentProcess() };
        unsafe { GetProcessWorkingSetSizeEx(me, &mut least, &mut most, &mut how) }.unwrap();
        assert!(least >= KEEP.0 && how & QUOTA_LIMITS_HARDWS_MIN_ENABLE.0 != 0);
        for part in [MB, 64 << 10] {
            let how = MEM_RESERVE | MEM_COMMIT;
            while !unsafe { VirtualAlloc(None, part, how, PAGE_READWRITE) }.is_null() {}
        }
        let window = vec![1u8; 8 * MB];
        assert!(SPARE.load(Acquire).is_null(), "it was not needed");
        println!("went on with {} bytes", std::hint::black_box(&window).len());
        std::hint::black_box(vec![1u8; 100 * MB]);
    }

    #[test]
    fn a_full_pc_costs_the_reserve_first_and_leaves_a_line_at_the_end() {
        let dir = crate::recorder::test_dir("full");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "steady::memory::tests::full",
                "--ignored",
                "--nocapture",
            ])
            .env("TC_FULL", &dir)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        assert!(out.contains("went on with 8388608 bytes"), "{out}");
        assert!(!child.status.success());
        let log = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(log.contains("out of memory at bytes:104857600"), "{log}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn our_memory_is_read_without_harm() {
        let some = vec![1u8; 3 * MB];
        let done = touch(usize::MAX);
        assert!(done > some.len(), "{done}");
    }
}
