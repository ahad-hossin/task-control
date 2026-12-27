//! The open connections of all processes. T5.

use std::net::SocketAddr;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Conn {
    pub pid: u32,
    pub udp: bool,
    pub local_port: u16,
    /// `None` for UDP and for a socket that only listens.
    pub remote: Option<SocketAddr>,
    /// Of TCP, as Windows numbers it; 0 for UDP.
    pub state: u32,
}

pub fn list() -> windows::core::Result<Vec<Conn>> {
    todo!("T5")
}
