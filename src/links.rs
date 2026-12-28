//! The network connections of processes. No administrator rights needed.
//!
//! The addresses of the other side are private: they are shown and nothing else. Never store, log
//! or hand on what `list` returns.

use std::collections::{BTreeMap, HashSet};
use std::ffi::c_void;
use std::net::IpAddr;

use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};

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

/// In the order of Windows, which counts from 1.
const STATES: [State; 12] = [
    State::Closed,
    State::Listening,
    State::SynSent,
    State::SynReceived,
    State::Established,
    State::FinWait1,
    State::FinWait2,
    State::CloseWait,
    State::Closing,
    State::LastAck,
    State::TimeWait,
    State::DeleteTcb,
];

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

/// One of the four tables: where the fields of a row are.
#[derive(Clone, Copy)]
struct Shape {
    udp: bool,
    v6: bool,
    size: usize,
    port: usize,
    pid: usize,
    /// State, address and port of the other side. A UDP row has none.
    to: Option<(usize, usize, usize)>,
}

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;
const SHAPES: [Shape; 4] = [
    shape(false, false, 24, 8, 20, Some((0, 12, 16))),
    shape(false, true, 56, 20, 52, Some((48, 24, 44))),
    shape(true, false, 12, 4, 8, None),
    shape(true, true, 28, 20, 24, None),
];

const fn shape(
    udp: bool,
    v6: bool,
    size: usize,
    port: usize,
    pid: usize,
    to: Option<(usize, usize, usize)>,
) -> Shape {
    Shape {
        udp,
        v6,
        size,
        port,
        pid,
        to,
    }
}

/// The rows of a table, of the processes in `pids`. A count that does not fit the table is refused.
fn parse(table: &[u8], s: Shape, pids: &HashSet<u32>) -> Option<Vec<Link>> {
    let number = |b: &[u8], at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    // A port is in the order of the network, in the first two bytes of its number.
    let port = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]);
    if table.len() < 4 {
        return None;
    }
    let count = number(table, 0) as usize;
    let rows = table[4..].get(..count.checked_mul(s.size)?)?;
    let one = |b: &[u8]| {
        let pid = number(b, s.pid);
        if !pids.contains(&pid) {
            return None;
        }
        let (mut state, mut to) = (State::Listening, None);
        if let Some((st, addr, at)) = s.to {
            state = (number(b, st) as usize)
                .checked_sub(1)
                .and_then(|i| STATES.get(i).copied())
                .unwrap_or(State::Closed);
            if state != State::Listening {
                let ip = if s.v6 {
                    let a: [u8; 16] = b[addr..addr + 16].try_into().ok()?;
                    IpAddr::from(a).to_canonical()
                } else {
                    IpAddr::from([b[addr], b[addr + 1], b[addr + 2], b[addr + 3]])
                };
                to = Some((ip, port(b, at)));
            }
        }
        Some(Link {
            pid,
            udp: s.udp,
            port: port(b, s.port),
            to,
            state,
            n: 1,
        })
    };
    Some(rows.chunks_exact(s.size).filter_map(one).collect())
}

/// Equal other side and state are one with a count. Those with another side come first, sorted by
/// its address, so that rows do not jump.
fn group(all: Vec<Link>) -> Vec<Link> {
    let mut out: BTreeMap<_, Link> = BTreeMap::new();
    for l in all {
        // What has no other side is told apart by its own port.
        let own = if l.to.is_none() { l.port } else { 0 };
        let key = (l.to.is_none(), l.to, l.udp, l.state as u8, own);
        out.entry(key).and_modify(|o| o.n += 1).or_insert(l);
    }
    out.into_values().collect()
}

/// A table as Windows gives it. `None`: it was not given.
fn table(ask: impl Fn(Option<*mut c_void>, &mut u32) -> u32) -> Option<Vec<u8>> {
    const NOT_SUPPORTED: u32 = 50;
    const TOO_SMALL: u32 = 122;
    let mut size = 0;
    let mut answer = ask(None, &mut size);
    for _ in 0..3 {
        if answer != TOO_SMALL {
            break;
        }
        // Of numbers, for the alignment. A table grows while it is asked for.
        let mut buf = vec![0u32; (size as usize + size as usize / 4) / 4 + 1];
        size = (buf.len() * 4) as u32;
        answer = ask(Some(buf.as_mut_ptr().cast()), &mut size);
        if answer == 0 {
            return Some(buf.iter().flat_map(|n| n.to_ne_bytes()).collect());
        }
    }
    // A PC without IPv6 has no such table.
    (answer == NOT_SUPPORTED).then(|| vec![0; 4])
}

/// The connections of these processes.
pub fn list(pids: &[u32]) -> Result<Vec<Link>, String> {
    let pids: HashSet<u32> = pids.iter().copied().collect();
    let mut all = Vec::new();
    for s in SHAPES {
        let family = if s.v6 { AF_INET6 } else { AF_INET };
        // SAFETY: the buffer, where there is one, is as large as `size` says.
        let bytes = table(|buf, size| unsafe {
            if s.udp {
                GetExtendedUdpTable(buf, size, false, family, UDP_TABLE_OWNER_PID, 0)
            } else {
                GetExtendedTcpTable(buf, size, false, family, TCP_TABLE_OWNER_PID_ALL, 0)
            }
        });
        let rows = bytes.and_then(|b| parse(&b, s, &pids));
        all.extend(rows.ok_or(t!("Windows cannot tell its connections now."))?);
    }
    Ok(group(all))
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream, UdpSocket};

    use super::*;

    fn row(s: Shape, state: u32, port: u16, to: (&[u8], u16), pid: u32) -> Vec<u8> {
        let mut b = vec![0; s.size];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(s.port, &port.to_be_bytes());
        put(s.pid, &pid.to_ne_bytes());
        if let Some((st, addr, at)) = s.to {
            put(st, &state.to_ne_bytes());
            put(addr, to.0);
            put(at, &to.1.to_be_bytes());
        }
        b
    }

    fn made(count: u32, rows: &[Vec<u8>]) -> Vec<u8> {
        let mut b = count.to_ne_bytes().to_vec();
        b.extend(rows.concat());
        b
    }

    fn mine() -> HashSet<u32> {
        [7].into()
    }

    #[test]
    fn rows_are_read_within_their_table() {
        let [v4, v6, udp, udp6] = SHAPES;
        let to: (&[u8], u16) = (&[93, 184, 216, 34], 443);
        let t = made(
            2,
            &[row(v4, 5, 50_000, to, 7), row(v4, 2, 8080, (&[0; 4], 9), 8)],
        );
        let got = parse(&t, v4, &mine()).unwrap();
        assert_eq!(got.len(), 1, "the other process is left out");
        assert_eq!((got[0].port, got[0].state), (50_000, State::Established));
        assert_eq!(got[0].to, Some((IpAddr::from([93, 184, 216, 34]), 443)));
        // A count that the table has no room for.
        for count in [3, u32::MAX] {
            assert_eq!(
                parse(&made(count, &[row(v4, 5, 1, to, 7)]), v4, &mine()),
                None
            );
        }
        assert_eq!(parse(&[1, 0], v4, &mine()), None);
        assert_eq!(parse(&made(0, &[]), v4, &mine()), Some(Vec::new()));
        // IPv6, and an IPv4 address inside one.
        let mut a = [0; 16];
        a[10..].copy_from_slice(&[0xFF, 0xFF, 10, 0, 0, 1]);
        let got = parse(&made(1, &[row(v6, 5, 1, (&a, 80), 7)]), v6, &mine()).unwrap();
        assert_eq!(got[0].to, Some((IpAddr::from([10, 0, 0, 1]), 80)));
        // Listening has no other side, and UDP never.
        let got = parse(&made(1, &[row(v4, 2, 80, to, 7)]), v4, &mine()).unwrap();
        assert_eq!((got[0].to, got[0].state), (None, State::Listening));
        for s in [udp, udp6] {
            let got = parse(&made(1, &[row(s, 0, 5353, to, 7)]), s, &mine()).unwrap();
            assert_eq!((got[0].udp, got[0].port, got[0].to), (true, 5353, None));
        }
    }

    #[test]
    fn equal_ones_are_one_and_the_order_stays() {
        let link = |to: Option<[u8; 4]>, port| Link {
            pid: 7,
            udp: false,
            port,
            to: to.map(|a| (IpAddr::from(a), 443)),
            state: match to {
                Some(_) => State::Established,
                None => State::Listening,
            },
            n: 1,
        };
        let a = [link(None, 80), link(Some([9, 0, 0, 1]), 1), link(None, 90)];
        let b = [link(Some([1, 0, 0, 1]), 2), link(Some([9, 0, 0, 1]), 3)];
        let got = group([&a[..], &b[..]].concat());
        let seen: Vec<(bool, u32)> = got.iter().map(|l| (l.to.is_some(), l.n)).collect();
        assert_eq!(seen, [(true, 1), (true, 2), (false, 1), (false, 1)]);
        let turned = group([&b[..], &a[..]].concat());
        let keys = |all: &[Link]| all.iter().map(|l| l.to).collect::<Vec<_>>();
        assert_eq!(keys(&got), keys(&turned));
    }

    /// Only this test's own connection. No address is printed.
    #[test]
    fn an_own_connection_is_found() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        let client = TcpStream::connect(at).unwrap();
        let _kept = server.accept().unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let got = list(&[std::process::id()]).unwrap();
        let has = |f: &dyn Fn(&Link) -> bool| got.iter().any(f);
        assert!(has(&|l| l.to == Some((at.ip(), at.port()))
            && l.port == client.local_addr().unwrap().port()));
        assert!(has(&|l| l.state == State::Listening && l.port == at.port()));
        assert!(has(&|l| l.udp && l.port == udp.local_addr().unwrap().port()));
        assert!(list(&[]).unwrap().is_empty());
    }
}
