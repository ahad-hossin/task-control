//! The open connections of all processes. T5.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};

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

// The numbers of `ADDRESS_FAMILY`, which sits behind a feature that is not enabled.
const V4: u32 = 2;
const V6: u32 = 23;
/// `MIB_TCP_STATE_LISTEN`.
const LISTEN: u32 = 2;

pub fn list() -> windows::core::Result<Vec<Conn>> {
    let tcp = |family| {
        move |buf: Option<*mut c_void>, size: *mut u32| {
            // SAFETY: `size` is the length of `buf`, or `buf` is not there.
            unsafe { GetExtendedTcpTable(buf, size, false, family, TCP_TABLE_OWNER_PID_ALL, 0) }
        }
    };
    let udp = |family| {
        move |buf: Option<*mut c_void>, size: *mut u32| {
            // SAFETY: as above.
            unsafe { GetExtendedUdpTable(buf, size, false, family, UDP_TABLE_OWNER_PID, 0) }
        }
    };
    let mut all = Vec::new();
    for r in rows::<MIB_TCPROW_OWNER_PID>(tcp(V4))? {
        let ip = Ipv4Addr::from(r.dwRemoteAddr.to_ne_bytes());
        all.push(Conn {
            pid: r.dwOwningPid,
            udp: false,
            local_port: port(r.dwLocalPort),
            remote: (r.dwState != LISTEN)
                .then(|| SocketAddr::new(IpAddr::V4(ip), port(r.dwRemotePort))),
            state: r.dwState,
        });
    }
    for r in rows::<MIB_TCP6ROW_OWNER_PID>(tcp(V6))? {
        let ip = Ipv6Addr::from(r.ucRemoteAddr);
        all.push(Conn {
            pid: r.dwOwningPid,
            udp: false,
            local_port: port(r.dwLocalPort),
            remote: (r.dwState != LISTEN)
                .then(|| SocketAddrV6::new(ip, port(r.dwRemotePort), 0, r.dwRemoteScopeId).into()),
            state: r.dwState,
        });
    }
    let open = |pid, local| Conn {
        pid,
        udp: true,
        local_port: port(local),
        remote: None,
        state: 0,
    };
    for r in rows::<MIB_UDPROW_OWNER_PID>(udp(V4))? {
        all.push(open(r.dwOwningPid, r.dwLocalPort));
    }
    for r in rows::<MIB_UDP6ROW_OWNER_PID>(udp(V6))? {
        all.push(open(r.dwOwningPid, r.dwLocalPort));
    }
    Ok(all)
}

/// A port as the tables give it: in the low two bytes, in network order.
fn port(raw: u32) -> u16 {
    u16::from_be(raw as u16)
}

/// The rows of one table: a count, then the rows. Each row type here is made of 4-byte numbers
/// and bytes, so it starts right after the count.
fn rows<T: Copy>(
    get: impl Fn(Option<*mut c_void>, *mut u32) -> u32,
) -> windows::core::Result<Vec<T>> {
    let mut size = 0;
    let mut code = get(None, &mut size);
    let mut buf = Vec::<u32>::new();
    // The table can grow between the two calls.
    for _ in 0..5 {
        if code != ERROR_INSUFFICIENT_BUFFER.0 {
            break;
        }
        buf = vec![0; (size as usize).div_ceil(4) + 256];
        size = (buf.len() * 4) as u32;
        code = get(Some(buf.as_mut_ptr().cast()), &mut size);
    }
    if code != NO_ERROR.0 {
        WIN32_ERROR(code).ok()?;
    }
    let Some((&count, rest)) = buf.split_first() else {
        return Ok(Vec::new());
    };
    let count = (count as usize).min(rest.len() * 4 / size_of::<T>());
    let first = rest.as_ptr().cast::<T>();
    // SAFETY: `count` rows fit in the buffer, and any bytes are a valid row.
    Ok((0..count)
        .map(|i| unsafe { first.add(i).read_unaligned() })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream, UdpSocket};

    #[test]
    fn own_sockets_are_found() {
        for host in ["127.0.0.1", "::1"] {
            let listener = TcpListener::bind((host, 0)).unwrap();
            let at = listener.local_addr().unwrap();
            let client = TcpStream::connect(at).unwrap();
            let udp = UdpSocket::bind((host, 0)).unwrap();
            let udp_port = udp.local_addr().unwrap().port();
            let all = list().unwrap();
            let mine = |port: u16, is_udp: bool| {
                all.iter().filter(move |c| {
                    c.pid == std::process::id() && c.local_port == port && c.udp == is_udp
                })
            };
            assert!(mine(at.port(), false).any(|c| c.state == LISTEN && c.remote.is_none()));
            let from = client.local_addr().unwrap().port();
            assert!(mine(from, false).any(|c| c.remote == Some(at)), "{host}");
            assert!(mine(udp_port, true).next().is_some(), "{host}");
        }
    }

    #[test]
    fn ports_are_in_network_order() {
        assert_eq!(port(u32::from_ne_bytes([0x1F, 0x90, 0, 0])), 8080);
    }
}
