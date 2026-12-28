//! What the browser has instead of the parts of `std` that need an operating system: a clock, and
//! the Windows additions as far as they are named. There are no threads: `spawn` does the
//! short jobs at once and refuses the others, and who waits for an answer lets `PUMP` work first.

pub use ::std::*;

#[link(wasm_import_module = "web")]
extern "C" {
    /// Milliseconds since the page was opened, and since 1970.
    fn clock() -> f64;
    fn unix() -> f64;
}

pub mod time {
    pub use ::std::time::{Duration, SystemTime, SystemTimeError, TryFromFloatSecsError, UNIX_EPOCH};
    use ::std::ops::{Add, AddAssign, Sub, SubAssign};

    /// Since long before the page was opened, so that something may lie before it.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub struct Instant(Duration);

    /// `SystemTime::now`, which the build puts here.
    pub fn system_now() -> SystemTime {
        // SAFETY: plain call.
        UNIX_EPOCH + Duration::from_secs_f64(unsafe { crate::unix() } / 1000.0)
    }

    impl Instant {
        pub fn now() -> Instant {
            // SAFETY: plain call.
            let ms = unsafe { crate::clock() };
            Instant(Duration::from_secs(1 << 30) + Duration::from_secs_f64(ms / 1000.0))
        }
        pub fn elapsed(&self) -> Duration {
            Instant::now().0.saturating_sub(self.0)
        }
        pub fn duration_since(&self, from: Instant) -> Duration {
            self.0.saturating_sub(from.0)
        }
        pub fn saturating_duration_since(&self, from: Instant) -> Duration {
            self.0.saturating_sub(from.0)
        }
        pub fn checked_duration_since(&self, from: Instant) -> Option<Duration> {
            self.0.checked_sub(from.0)
        }
        pub fn checked_add(&self, d: Duration) -> Option<Instant> {
            self.0.checked_add(d).map(Instant)
        }
        pub fn checked_sub(&self, d: Duration) -> Option<Instant> {
            self.0.checked_sub(d).map(Instant)
        }
    }

    macro_rules! sums {
        ($t:ident) => {
            impl Add<Duration> for $t {
                type Output = $t;
                fn add(self, d: Duration) -> $t {
                    $t(self.0 + d)
                }
            }
            impl Sub<Duration> for $t {
                type Output = $t;
                fn sub(self, d: Duration) -> $t {
                    $t(self.0.saturating_sub(d))
                }
            }
            impl AddAssign<Duration> for $t {
                fn add_assign(&mut self, d: Duration) {
                    self.0 += d;
                }
            }
            impl SubAssign<Duration> for $t {
                fn sub_assign(&mut self, d: Duration) {
                    self.0 = self.0.saturating_sub(d);
                }
            }
        };
    }
    sums!(Instant);
    impl Sub<Instant> for Instant {
        type Output = Duration;
        fn sub(self, from: Instant) -> Duration {
            self.0.saturating_sub(from.0)
        }
    }
}

pub mod thread {
    pub use ::std::thread::{current, panicking, AccessError, LocalKey, Result, Thread, ThreadId};
    use ::std::io;
    use ::std::num::NonZeroUsize;
    use ::std::time::Duration;

    /// What a thread that runs at once came to.
    pub struct JoinHandle<T>(Option<T>);
    impl<T> JoinHandle<T> {
        pub fn join(self) -> Result<T> {
            self.0.ok_or_else(|| Box::new("no threads") as _)
        }
        pub fn is_finished(&self) -> bool {
            true
        }
        pub fn thread(&self) -> &Thread {
            unreachable!()
        }
    }

    /// Threads with one short job, which can as well be done at once.
    const AT_ONCE: [&str; 4] = ["work", "open", "search", "icons"];

    #[derive(Default)]
    pub struct Builder(String);
    impl Builder {
        pub fn new() -> Builder {
            Builder::default()
        }
        pub fn name(self, name: String) -> Builder {
            Builder(name)
        }
        pub fn stack_size(self, _: usize) -> Builder {
            self
        }
        pub fn spawn<F: FnOnce() -> T + Send + 'static, T: Send + 'static>(
            self,
            f: F,
        ) -> io::Result<JoinHandle<T>> {
            if AT_ONCE.contains(&self.0.as_str()) {
                return Ok(JoinHandle(Some(f())));
            }
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    pub fn spawn<F: FnOnce() -> T + Send + 'static, T: Send + 'static>(_: F) -> JoinHandle<T> {
        JoinHandle(None)
    }
    pub fn sleep(_: Duration) {}
    pub fn yield_now() {}
    pub fn park_timeout(_: Duration) {}
    /// What the made-up PC has.
    pub fn available_parallelism() -> io::Result<NonZeroUsize> {
        Ok(NonZeroUsize::new(16).unwrap())
    }
}

/// What a thread would have done meanwhile.
pub static PUMP: ::std::sync::OnceLock<fn()> = ::std::sync::OnceLock::new();

fn pump() {
    if let Some(pump) = PUMP.get() {
        pump();
    }
}

pub mod sync {
    pub use ::std::sync::*;

    pub mod mpsc {
        use ::std::sync::mpsc as real;
        pub use real::{
            IntoIter, RecvError, RecvTimeoutError, SendError, Sender, SyncSender, TryIter,
            TryRecvError, TrySendError,
        };

        pub struct Receiver<T>(real::Receiver<T>);

        pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
            let (tx, rx) = real::channel();
            (tx, Receiver(rx))
        }
        pub fn sync_channel<T>(most: usize) -> (SyncSender<T>, Receiver<T>) {
            let (tx, rx) = real::sync_channel(most);
            (tx, Receiver(rx))
        }

        impl<T> Receiver<T> {
            pub fn try_recv(&self) -> Result<T, TryRecvError> {
                self.0.try_recv()
            }
            pub fn try_iter(&self) -> TryIter<'_, T> {
                self.0.try_iter()
            }
            pub fn recv(&self) -> Result<T, RecvError> {
                crate::pump();
                self.0.try_recv().map_err(|_| RecvError)
            }
            pub fn recv_timeout(
                &self,
                _: ::std::time::Duration,
            ) -> Result<T, RecvTimeoutError> {
                crate::pump();
                self.0.try_recv().map_err(|_| RecvTimeoutError::Timeout)
            }
            pub fn iter(&self) -> TryIter<'_, T> {
                self.0.try_iter()
            }
        }
        impl<T> IntoIterator for Receiver<T> {
            type Item = T;
            type IntoIter = IntoIter<T>;
            fn into_iter(self) -> IntoIter<T> {
                self.0.into_iter()
            }
        }
    }
}

/// The history lies in memory, so its folder needs not be there.
pub mod env {
    pub use ::std::env::*;
    pub fn temp_dir() -> ::std::path::PathBuf {
        "/".into()
    }
}
pub mod fs {
    pub use ::std::fs::*;
    pub fn create_dir_all(_: impl AsRef<::std::path::Path>) -> ::std::io::Result<()> {
        Ok(())
    }
}

pub mod process {
    pub use ::std::process::*;
    pub fn id() -> u32 {
        1000
    }
}

pub mod arch {
    pub use ::std::arch::*;
    pub mod x86_64 {
        /// Counts of the processor: none.
        ///
        /// # Safety
        /// None is needed.
        pub unsafe fn _rdtsc() -> u64 {
            0
        }
        #[derive(Default)]
        pub struct CpuidResult {
            pub eax: u32,
            pub ebx: u32,
            pub ecx: u32,
            pub edx: u32,
        }
        pub fn __cpuid(_: u32) -> CpuidResult {
            CpuidResult::default()
        }
    }
}

pub mod os {
    pub use ::std::os::*;
    /// Never reached: only what the compiler wants to see.
    pub mod windows {
        pub mod ffi {
            use ::std::ffi::{OsStr, OsString};
            pub trait OsStrExt {
                fn encode_wide(&self) -> ::std::vec::IntoIter<u16>;
            }
            impl OsStrExt for OsStr {
                fn encode_wide(&self) -> ::std::vec::IntoIter<u16> {
                    let all: Vec<u16> = self.to_string_lossy().encode_utf16().collect();
                    all.into_iter()
                }
            }
            pub trait OsStringExt {
                fn from_wide(wide: &[u16]) -> Self;
            }
            impl OsStringExt for OsString {
                fn from_wide(wide: &[u16]) -> Self {
                    String::from_utf16_lossy(wide).into()
                }
            }
        }
        pub mod io {
            pub type RawHandle = *mut ::std::ffi::c_void;
            pub trait AsRawHandle {
                fn as_raw_handle(&self) -> RawHandle;
            }
            impl<T> AsRawHandle for T {
                fn as_raw_handle(&self) -> RawHandle {
                    ::std::ptr::null_mut()
                }
            }
            pub trait FromRawHandle: Sized {
                /// # Safety
                /// As in `std`.
                unsafe fn from_raw_handle(_: RawHandle) -> Self {
                    unreachable!()
                }
            }
            impl FromRawHandle for ::std::fs::File {}
            impl FromRawHandle for ::std::io::PipeReader {}
        }
        pub mod fs {
            use ::std::fs::{File, Metadata, OpenOptions};
            use ::std::io::{ErrorKind, Result};
            use ::std::path::Path;
            pub trait MetadataExt {
                fn file_attributes(&self) -> u32 {
                    0
                }
                fn last_write_time(&self) -> u64 {
                    0
                }
                fn last_access_time(&self) -> u64 {
                    0
                }
                fn creation_time(&self) -> u64 {
                    0
                }
                fn file_size(&self) -> u64 {
                    0
                }
            }
            impl MetadataExt for Metadata {}
            pub trait OpenOptionsExt {
                fn access_mode(&mut self, _: u32) -> &mut Self {
                    self
                }
                fn share_mode(&mut self, _: u32) -> &mut Self {
                    self
                }
                fn custom_flags(&mut self, _: u32) -> &mut Self {
                    self
                }
                fn attributes(&mut self, _: u32) -> &mut Self {
                    self
                }
                fn security_qos_flags(&mut self, _: u32) -> &mut Self {
                    self
                }
            }
            impl OpenOptionsExt for OpenOptions {}
            pub trait FileExt {
                fn seek_read(&self, _: &mut [u8], _: u64) -> Result<usize> {
                    Err(ErrorKind::Unsupported.into())
                }
                fn seek_write(&self, _: &[u8], _: u64) -> Result<usize> {
                    Err(ErrorKind::Unsupported.into())
                }
            }
            impl FileExt for File {}
            pub fn symlink_dir(_: impl AsRef<Path>, _: impl AsRef<Path>) -> Result<()> {
                Err(ErrorKind::Unsupported.into())
            }
            pub fn symlink_file(_: impl AsRef<Path>, _: impl AsRef<Path>) -> Result<()> {
                Err(ErrorKind::Unsupported.into())
            }
        }
        pub mod process {
            use ::std::process::Command;
            pub trait CommandExt {
                fn creation_flags(&mut self, _: u32) -> &mut Self {
                    self
                }
                fn raw_arg(&mut self, _: impl AsRef<::std::ffi::OsStr>) -> &mut Self {
                    self
                }
            }
            impl CommandExt for Command {}
        }
    }
}
