use super::Options;
use anyhow::{Context, Result, ensure};
use if_addrs::{IfAddr, Ifv4Addr};
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    thread,
    time::{Duration, Instant},
};

const XLED_PORT: u16 = 5555;
const REQUEST: &[u8] = b"\x01discover";
const WINDOW: Duration = Duration::from_millis(750);
const MAX_INTERFACES: usize = 8;
const MAX_PEERS: usize = 32;
const MAX_DATAGRAMS: usize = 256;

#[derive(Clone, Copy)]
struct Lan {
    local: Ipv4Addr,
    network: Ipv4Addr,
    broadcast: Ipv4Addr,
    mask: u32,
}

impl Lan {
    fn new(addr: Ifv4Addr) -> Option<Self> {
        let local = addr.ip;
        let broadcast = addr.broadcast?;
        if !local.is_private() || !broadcast.is_private() || !(1..=30).contains(&addr.prefixlen) {
            return None;
        }
        let mask = u32::MAX << (32 - addr.prefixlen);
        let network = local.to_bits() & mask;
        if mask != addr.netmask.to_bits() || broadcast.to_bits() != network | !mask {
            return None;
        }
        Some(Self {
            local,
            network: Ipv4Addr::from_bits(network),
            broadcast,
            mask,
        })
    }

    fn accepts(self, ip: Ipv4Addr) -> bool {
        ip.is_private()
            && ip != self.local
            && ip != self.network
            && ip != self.broadcast
            && ip.to_bits() & self.mask == self.network.to_bits()
    }
}

enum Scope {
    Lan(Lan),
    Fixture { local: Ipv4Addr, peer: SocketAddrV4 },
}

impl Scope {
    fn probe(&self) -> io::Result<UdpSocket> {
        let (bind, port, dest) = match *self {
            Self::Lan(lan) => (
                lan.local,
                XLED_PORT,
                SocketAddrV4::new(lan.broadcast, XLED_PORT),
            ),
            Self::Fixture { local, peer } => (local, 0, peer),
        };
        let socket = UdpSocket::bind((bind, port))?;
        socket.set_nonblocking(true)?;
        if matches!(self, Self::Lan(_)) {
            socket.set_broadcast(true)?;
        }
        if socket.send_to(REQUEST, dest)? != REQUEST.len() {
            return Err(io::Error::other("short discovery datagram"));
        }
        Ok(socket)
    }

    fn accepts(&self, source: SocketAddrV4) -> bool {
        match *self {
            Self::Lan(lan) => lan.accepts(*source.ip()),
            Self::Fixture { peer, .. } => source == peer,
        }
    }
}

fn scopes(options: &Options) -> Result<Vec<Scope>> {
    if let Some((discovery, _, _)) = options.fixture {
        return Ok(vec![Scope::Fixture {
            local: options.interface.unwrap_or(Ipv4Addr::LOCALHOST),
            peer: SocketAddrV4::new(Ipv4Addr::LOCALHOST, discovery),
        }]);
    }
    let mut lans = BTreeMap::new();
    for interface in
        if_addrs::get_if_addrs().context("could not enumerate private IPv4 interfaces")?
    {
        if !interface.is_oper_up() || interface.is_p2p() {
            continue;
        }
        if let IfAddr::V4(addr) = interface.addr
            && options.interface.is_none_or(|ip| ip == addr.ip)
            && let Some(lan) = Lan::new(addr)
        {
            lans.entry(lan.local).or_insert(Scope::Lan(lan));
        }
    }
    ensure!(
        options.interface.is_none() || !lans.is_empty(),
        "requested interface has no active private IPv4 broadcast address"
    );
    Ok(lans.into_values().take(MAX_INTERFACES).collect())
}

pub(super) fn discover(options: &Options) -> Result<BTreeMap<Ipv4Addr, String>> {
    let scopes = scopes(options)?;
    if scopes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let probes: Vec<_> = scopes
        .into_iter()
        .filter_map(|scope| scope.probe().ok().map(|socket| (scope, socket)))
        .collect();
    ensure!(
        !probes.is_empty(),
        "could not send a discovery probe on any selected interface"
    );
    let deadline = Instant::now() + WINDOW;
    let mut peers = BTreeMap::new();
    let mut remaining = MAX_DATAGRAMS;
    // Maximum valid payload is 27 bytes. A larger buffer lets us reject malformed
    // datagrams even when the OS truncates them to the receive buffer length.
    let mut buf = [0; 128];
    'window: while Instant::now() < deadline {
        let mut received = false;
        for (scope, socket) in &probes {
            match socket.recv_from(&mut buf) {
                Ok((len, source)) => {
                    received = true;
                    remaining -= 1;
                    if let SocketAddr::V4(source) = source
                        && scope.accepts(source)
                        && let Some(id) = decode_reply(&buf[..len], *source.ip())
                    {
                        peers.entry(*source.ip()).or_insert_with(|| id.to_owned());
                    }
                    if remaining == 0 || peers.len() == MAX_PEERS {
                        break 'window;
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                Err(_) => {} // Other interfaces can still provide replies.
            }
        }
        if !received {
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(peers)
}

// The protocol prose misprints the hex marker. Its reference client and
// captured test packet agree on ASCII "OK", reversed IPv4 and NUL-terminated ID.
pub(super) fn decode_reply(packet: &[u8], source: Ipv4Addr) -> Option<&str> {
    let [a, b, c, d, b'O', b'K', id @ .., 0] = packet else {
        return None;
    };
    if Ipv4Addr::new(*d, *c, *b, *a) != source {
        return None;
    }
    let suffix = id.strip_prefix(b"Twinkly_")?;
    if !matches!(suffix.len(), 6 | 12)
        || !suffix
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F'))
    {
        return None;
    }
    std::str::from_utf8(id).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_network_scope_matches_only_hosts_on_its_private_subnet() {
        let addr = Ifv4Addr {
            ip: Ipv4Addr::new(192, 168, 10, 5),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            broadcast: Some(Ipv4Addr::new(192, 168, 10, 255)),
            prefixlen: 24,
        };
        let lan = Lan::new(addr.clone()).unwrap();
        let accepts =
            |ip: &str| Scope::Lan(lan).accepts(SocketAddrV4::new(ip.parse().unwrap(), XLED_PORT));
        assert!(accepts("192.168.10.8"));
        for invalid in [
            "192.168.10.0",
            "192.168.10.5",
            "192.168.10.255",
            "192.168.11.8",
            "8.8.8.8",
            "127.0.0.1",
        ] {
            assert!(!accepts(invalid));
        }
        assert!(
            Lan::new(Ifv4Addr {
                broadcast: Some(Ipv4Addr::BROADCAST),
                ..addr
            })
            .is_none()
        );
    }
}
