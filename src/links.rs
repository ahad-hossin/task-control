//! The network connections of processes. No administrator rights needed.

use std::net::IpAddr;

/// The state of a TCP connection. A UDP one is `Listening`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Closed,
    Listening,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    DeleteTcb,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Link {
    pub pid: u32,
    pub udp: bool,
    pub port: u16,
    pub to: Option<(IpAddr, u16)>,
    pub state: State,
    /// How many are equal to this one.
    pub n: u32,
}

/// The connections of these processes.
pub fn list(_pids: &[u32]) -> Result<Vec<Link>, String> {
    Ok(Vec::new())
}
