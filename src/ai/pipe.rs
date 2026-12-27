//! The named pipe between the translator and the running program. T3.

use windows::Win32::Foundation::HANDLE;

pub struct Server {}

pub struct Conn {}

/// Who started the translator.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Caller {
    pub path: String,
    /// Only of a valid signature.
    pub signer: Option<String>,
    pub sha256: Option<[u8; 32]>,
}

/// Another program has the name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Taken;

/// There is no server of ours to talk to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Absent;

impl Server {
    pub fn open(_name: &str, _sddl: &str) -> Result<Server, Taken> {
        todo!("T3")
    }

    /// The next connection, or `None` when `stop` is set.
    pub fn next(&self, _stop: HANDLE) -> Option<Conn> {
        todo!("T3")
    }
}

impl Conn {
    pub fn read(&self) -> Option<Vec<u8>> {
        todo!("T3")
    }

    pub fn write(&self, _bytes: &[u8]) -> bool {
        todo!("T3")
    }

    pub fn caller(&self) -> Option<Caller> {
        todo!("T3")
    }
}

/// One request and its answer, for the translator.
pub fn ask(_name: &str, _bytes: &[u8]) -> Result<Vec<u8>, Absent> {
    todo!("T3")
}
