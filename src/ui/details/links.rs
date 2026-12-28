//! The network connections of the app. A card of the details panel.
//!
//! The addresses are private: they are drawn and nothing else.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use super::{Part, Press, Seen, CARD_IDS, CARD_ID_STEP, OWNER};
use crate::lang;
use crate::links::{self, Link, State};
use crate::recorder::{Reply, Shared};
use crate::ui::gfx::Rect;
use crate::ui::screens::Cmd;

const SHOW: u32 = CARD_IDS + 13 * CARD_ID_STEP;
const ALL: u32 = SHOW + 1;
const FIRST: usize = 8;
/// More rows than this are of no use to anybody.
const MOST: usize = 500;
/// While the list is open. A little under, as a tick is not exact.
const AGAIN: Duration = Duration::from_millis(1900);

#[derive(Default)]
pub(super) struct Card {
    got: Option<Result<Vec<Link>, String>>,
    /// Request ID of the question that is out.
    asked: Option<u64>,
    at: Option<Instant>,
    open: bool,
    all: bool,
}

impl Card {
    /// One question at a time.
    fn ask(&mut self, d: &Seen) {
        if self.asked.is_some() {
            return;
        }
        let id = Shared::new_id(OWNER);
        let pids: Vec<u32> = d.procs.iter().map(|k| k.pid).collect();
        self.asked = Some(id);
        self.at = Some(Instant::now());
        d.shared.work(id, move || Reply::Links(links::list(&pids)));
    }
}

/// Where the other side is, as far as its address tells.
fn place(ip: IpAddr) -> &'static str {
    let near = match ip {
        IpAddr::V4(a) => a.is_private() || a.is_link_local(),
        // Unique local and link local.
        IpAddr::V6(a) => a.segments()[0] & 0xFE00 == 0xFC00 || a.segments()[0] & 0xFFC0 == 0xFE80,
    };
    match (ip.is_loopback(), near) {
        (true, _) => n!("this PC"),
        (_, true) => n!("your network"),
        _ => n!("internet"),
    }
}

/// Icon, what stands at the left and at the right.
fn words(l: &Link) -> (&'static str, String, String) {
    let times = |s: String| match l.n > 1 {
        true => tf!("{what}, {n} times", what = s, n = l.n),
        false => s,
    };
    let Some((ip, port)) = l.to else {
        let (what, right) = match l.udp {
            true => (
                t!("Waits for messages"),
                tf!("port {port} (UDP)", port = l.port),
            ),
            false => (
                t!("Waits to be contacted"),
                tf!("port {port}", port = l.port),
            ),
        };
        return ("server_minimalistic", what.into(), times(right));
    };
    let near = place(ip);
    let there = lang::get(near);
    let right = match port {
        80 | 443 => tf!("web, {near}", near = there),
        port => tf!("{near}, port {port}", near = there, port = port),
    };
    let right = match l.state {
        State::Established => right,
        State::SynSent | State::SynReceived => tf!("{what}, connecting", what = right),
        _ => tf!("{what}, closing", what = right),
    };
    let icon = if near == "internet" {
        "global"
    } else {
        "monitor"
    };
    (icon, ip.to_string(), times(right))
}

impl super::Card for Card {
    fn tick(&mut self, d: &Seen) -> bool {
        if d.procs.is_empty() {
            let had = self.got.take().is_some();
            self.asked = None;
            return had;
        }
        // Closed, only the count is wanted, once.
        let due = self.at.is_none_or(|t| self.open && t.elapsed() >= AGAIN);
        if self.got.is_none() || due {
            self.ask(d);
        }
        false
    }

    fn parts(&self, d: &Seen) -> Vec<Part> {
        if d.procs.is_empty() {
            return Vec::new();
        }
        let mut out = vec![Part::Head(t!("Connections").into(), None)];
        let gray = |s: &str| Part::Words(s.into(), true);
        let all = match &self.got {
            None => {
                out.push(gray(t!("Looking\u{2026}")));
                return out;
            }
            Some(Err(why)) => {
                out.push(gray(why));
                return out;
            }
            Some(Ok(all)) => all,
        };
        if all.is_empty() {
            out.push(gray(t!("No connections.")));
            return out;
        }
        let n: u32 = all.iter().filter(|l| l.to.is_some()).map(|l| l.n).sum();
        let count = match n {
            0 => t!("No connection now").into(),
            n => tn!(n, "{n} connection", "{n} connections"),
        };
        let (label, name) = match self.open {
            true => (t!("Hide"), t!("Hide: connections")),
            false => (t!("Show"), t!("Show: connections")),
        };
        let show = Press::new(SHOW, label, name, true);
        let rows = all.len().min(MOST);
        let mut buttons = vec![show];
        if self.open && rows > FIRST {
            let (label, name) = match self.all {
                true => (
                    t!("Show fewer").to_string(),
                    t!("Show fewer: connections").to_string(),
                ),
                false => (
                    tf!("Show all {rows}", rows = rows),
                    tf!("Show all {rows}: connections", rows = rows),
                ),
            };
            buttons.insert(0, Press::new(ALL, label, name, true));
        }
        out.push(Part::Line("global", count, Err(buttons)));
        if !self.open {
            return out;
        }
        let shown = if self.all { rows } else { rows.min(FIRST) };
        for l in &all[..shown] {
            let (icon, text, right) = words(l);
            out.push(Part::Line(icon, text, Ok(right)));
        }
        if all.iter().any(|l| l.udp) {
            out.push(gray(t!("UDP has no fixed other side.")));
        }
        out.push(gray(t!(
            "A port is a number for one service at an address. Only addresses are shown: no \
             names are looked up and nothing is kept."
        )));
        out
    }

    fn action(&mut self, a: u32, _at: Rect, d: &Seen, _out: &mut Vec<Cmd>) -> bool {
        match a {
            SHOW => {
                self.open = !self.open;
                self.all = false;
                if self.open {
                    self.ask(d);
                }
            }
            ALL => self.all = !self.all,
            _ => return false,
        }
        true
    }

    fn reply(&mut self, id: u64, r: &Reply) -> bool {
        if self.asked != Some(id) {
            return false;
        }
        self.asked = None;
        self.got = Some(match r {
            Reply::Links(got) => got.clone(),
            _ => Err(t!("Windows cannot tell its connections now.").into()),
        });
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Made-up connections, for the tests and pictures of the panel.
    pub(in super::super) fn some(n: u8) -> Vec<Link> {
        let link = |udp, port, to: Option<(&str, u16)>, state, n| Link {
            pid: 100,
            udp,
            port,
            to: to.map(|(ip, port)| (ip.parse().unwrap(), port)),
            state,
            n,
        };
        let up = State::Established;
        let mut all = vec![
            link(false, 50_000, Some(("127.0.0.1", 9222)), up, 1),
            link(false, 50_001, Some(("192.168.1.20", 445)), up, 1),
            link(false, 50_002, Some(("203.0.113.7", 443)), up, 6),
            link(
                false,
                50_003,
                Some(("2001:db8:85a3:8d3:1319:8a2e:370:7348", 5228)),
                State::CloseWait,
                1,
            ),
        ];
        all.extend((0..n).map(|i| {
            let ip = format!("198.51.100.{i}");
            link(false, 50_100, Some((&ip, 443)), State::SynSent, 1)
        }));
        all.push(link(false, 8080, None, State::Listening, 1));
        all.push(link(true, 5353, None, State::Listening, 2));
        all
    }

    #[test]
    fn rows_say_where_without_jargon() {
        let all: Vec<_> = some(0).iter().map(words).collect();
        let right: Vec<&str> = all.iter().map(|w| w.2.as_str()).collect();
        assert_eq!(
            right,
            [
                "this PC, port 9222",
                "your network, port 445",
                "web, internet, 6 times",
                "internet, port 5228, closing",
                "port 8080",
                "port 5353 (UDP), 2 times",
            ]
        );
        for (ip, want) in [
            ("::1", "this PC"),
            ("fd00::1", "your network"),
            ("fe80::1", "your network"),
            ("10.1.2.3", "your network"),
            ("169.254.0.1", "your network"),
            ("8.8.8.8", "internet"),
        ] {
            assert_eq!(place(ip.parse().unwrap()), want);
        }
    }

    pub(in super::super) fn open(card: &mut Card, n: u8) {
        card.got = Some(Ok(some(n)));
        card.open = true;
        card.at = Some(Instant::now());
    }
}
