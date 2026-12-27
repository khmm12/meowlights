//! Opt-in DNS-SD hints. Discovery neither connects nor establishes trust;
//! pairing still requires an invitation.
use anyhow::{Context, Result, ensure};
use mdns_sd::{
    DaemonStatus, IfKind, IfPredicate, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo,
    instance_name_unescaped,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    time::{Duration, Instant},
};

const SERVICE: &str = "_meowlights._tcp.local.";
const WAIT: Duration = Duration::from_secs(1);
const SEARCH: Duration = Duration::from_secs(3);
const MAX_SERVERS: usize = 128;

struct Daemon(ServiceDaemon);

impl Daemon {
    fn open(listen: Option<Ipv4Addr>) -> Result<Self> {
        let daemon = Self(ServiceDaemon::new()?);
        // Never register or browse with the default all-interface selection.
        // IfKind::Addr expands to an interface index (including aliases), so
        // use an exact predicate that also applies to future address changes.
        daemon.0.disable_interface(IfKind::All)?;
        daemon.0.enable_interface(IfKind::Predicate(IfPredicate::new(move |i| {
            matches!(i.ip(), IpAddr::V4(ip) if ip.is_private() && listen.is_none_or(|a| a == ip))
        })))?;
        let status = daemon
            .0
            .status()?
            .recv_timeout(WAIT)
            .context("mDNS setup timed out")?;
        let DaemonStatus::Running(state) = status else {
            anyhow::bail!("mDNS daemon stopped");
        };
        ensure!(
            state.ipv4_socket().is_bound(),
            "mDNS IPv4 socket unavailable"
        );
        if let Some(ip) = listen {
            let interfaces = state.enabled_intfs();
            ensure!(
                interfaces.len() == 1
                    && interfaces[0].ipv6().is_none()
                    && interfaces[0]
                        .ipv4()
                        .is_some_and(|v4| v4.is_joined() && v4.addrs() == [IpAddr::V4(ip)]),
                "mDNS requires one available private LAN interface matching the endpoint"
            );
        }
        Ok(daemon)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Ok(status) = self.0.shutdown() {
            let _ = status.recv_timeout(WAIT);
        }
    }
}

/// Keep this guard alive only while the server is running.
#[must_use]
pub struct Advertisement {
    daemon: Daemon,
    fullname: String,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        if let Ok(status) = self.daemon.0.unregister(&self.fullname) {
            let _ = status.recv_timeout(WAIT);
        }
    }
}

fn valid_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " ._-()".contains(c))
}

fn valid_version(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    version.len() <= 64
        && core.split('.').count() == 3
        && core
            .split('.')
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

fn service(name: &str, listen: SocketAddrV4, scheme: &str) -> Result<ServiceInfo> {
    ensure!(
        valid_name(name),
        "expected a 1–63 byte server name using letters, numbers, spaces or ._-()"
    );
    ensure!(
        listen.ip().is_private() && listen.port() != 0,
        "mDNS requires a private LAN IPv4 endpoint with a fixed port"
    );
    let ip = IpAddr::V4(*listen.ip());
    // Don't publish the machine's hostname or auto-include its other addresses.
    let host = format!("meowlights-{:08x}.local.", u32::from(*listen.ip()));
    let mut info = ServiceInfo::new(
        SERVICE,
        name,
        &host,
        ip,
        listen.port(),
        &[("version", env!("CARGO_PKG_VERSION")), ("scheme", scheme)][..],
    )?;
    info.set_interfaces(vec![IfKind::Addr(ip)]);
    Ok(info)
}

pub fn advertise(name: &str, listen: SocketAddrV4, scheme: &str) -> Result<Advertisement> {
    let info = service(name, listen, scheme)?;
    let daemon = Daemon::open(Some(*listen.ip()))?;
    let fullname = info.get_fullname().to_owned();
    daemon.0.register(info)?;
    Ok(Advertisement { daemon, fullname })
}

#[derive(Default)]
struct Servers(BTreeMap<SocketAddrV4, (String, String, &'static str)>);

impl Servers {
    fn update(&mut self, event: ServiceEvent) {
        match event {
            ServiceEvent::ServiceResolved(info) => self.resolved(&info),
            ServiceEvent::ServiceRemoved(ty, fullname) if ty == SERVICE => {
                let removed = instance_name_unescaped(&fullname);
                self.0.retain(|_, (name, ..)| *name != removed);
            }
            _ => {}
        }
    }

    fn resolved(&mut self, info: &ResolvedService) {
        if !info.is_valid() || info.ty_domain != SERVICE || info.port == 0 {
            return;
        }
        let name = instance_name_unescaped(&info.fullname);
        let version = info.get_property_val_str("version").unwrap_or_default();
        let scheme = match info.get_property_val_str("scheme") {
            Some("http") => "http",
            Some("https") => "https",
            _ => return,
        };
        if !valid_name(&name)
            || info.fullname != format!("{}.{SERVICE}", name.replace('.', "\\."))
            || !valid_version(version)
        {
            return;
        }
        self.0.retain(|_, (old, ..)| *old != name);
        for ip in info.get_addresses_v4() {
            if ip.is_private() && self.0.len() < MAX_SERVERS {
                self.0.insert(
                    SocketAddrV4::new(ip, info.port),
                    (name.clone(), version.to_owned(), scheme),
                );
            }
        }
    }

    fn json(&self) -> Value {
        let servers: Vec<_> = self.0.iter().map(|(addr, (name, version, scheme))| {
            json!({"name":name, "endpoint":format!("{scheme}://{addr}"), "version":version})
        }).collect();
        json!({"ok":true, "servers":servers})
    }
}

/// Browse private IPv4 interfaces for a fixed time, without contacting servers.
pub fn discover() -> Result<Value> {
    let daemon = Daemon::open(None)?;
    let events = daemon.0.browse(SERVICE)?;
    let mut servers = Servers::default();
    let deadline = Instant::now() + SEARCH;
    while Instant::now() < deadline {
        let Ok(event) = events.recv_deadline(deadline) else {
            ensure!(!events.is_disconnected(), "mDNS daemon stopped");
            break;
        };
        servers.update(event);
    }
    daemon.0.stop_browse(SERVICE)?;
    Ok(servers.json())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTEN: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 232, 0, 1), 7491);

    #[test]
    fn private_fixed_listener_and_printable_instance_required() {
        for addr in [
            "0.0.0.0:1",
            "127.0.0.1:7491",
            "10.0.0.1:0",
            "100.64.0.1:80",
            "8.8.8.8:53",
        ] {
            assert!(service("Studio", addr.parse().unwrap(), "https").is_err());
        }
        for name in [
            "",
            " ",
            " Studio",
            "Studio\n",
            "bad\x1b[2J",
            &"Я".repeat(32),
        ] {
            assert!(service(name, LISTEN, "https").is_err());
        }
    }

    #[test]
    fn round_trip_only_discloses_the_selected_endpoint_name_and_version() {
        let info = service("Ёлка 1.2", LISTEN, "https")
            .unwrap()
            .as_resolved_service();
        assert_eq!(info.get_properties().len(), 2);
        assert_eq!(info.get_addresses().len(), 1);
        let mut servers = Servers::default();
        for _ in 0..2 {
            servers.update(ServiceEvent::ServiceResolved(Box::new(info.clone())));
        }
        assert_eq!(
            servers.json(),
            json!({"ok":true,"servers":[{
                "name":"Ёлка 1.2", "endpoint":"https://10.232.0.1:7491", "version":env!("CARGO_PKG_VERSION")
            }]})
        );
        servers.update(ServiceEvent::ServiceRemoved(SERVICE.into(), info.fullname));
        assert_eq!(servers.json(), json!({"ok":true,"servers":[]}));
    }

    #[test]
    fn untrusted_records_are_filtered_before_display() {
        let mut servers = Servers::default();
        for (ty, name, port, version) in [
            ("_http._tcp.local.", "HTTP", 80, "1.2.3"),
            (SERVICE, "bad\nname", 80, "1.2.3"),
            (SERVICE, "Studio", 0, "1.2.3"),
            (SERVICE, "Studio", 80, ""),
            (SERVICE, "Studio", 80, "1.invalid"),
            (SERVICE, "Studio", 80, "1.2.3\n"),
        ] {
            let info = ServiceInfo::new(
                ty,
                name,
                "test.local.",
                "192.168.10.2",
                port,
                &[("version", version), ("scheme", "https")][..],
            )
            .unwrap();
            servers.resolved(&info.as_resolved_service());
            assert_eq!(servers.json()["servers"], json!([]));
        }
        let info = ServiceInfo::new(
            SERVICE,
            "Studio",
            "test.local.",
            "::1,127.0.0.1,8.8.8.8,100.64.0.1,169.254.1.1,192.168.10.2",
            80,
            &[
                ("version", "1.2.3"),
                ("scheme", "https"),
                ("other", "ignored"),
            ][..],
        )
        .unwrap();
        servers.resolved(&info.as_resolved_service());
        assert_eq!(
            servers.json()["servers"],
            json!([{
                "name":"Studio", "endpoint":"https://192.168.10.2:80", "version":"1.2.3"
            }])
        );
    }

    // Run in a fresh `unshare -Urn` namespace with multicast enabled on lo
    // and 10.232.0.1/24 assigned to lo. Never browse a host network in tests.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an isolated loopback-only network namespace"]
    fn isolated_loopback() {
        let dev = std::fs::read_to_string("/proc/net/dev").unwrap();
        let interfaces: Vec<_> = dev
            .lines()
            .skip(2)
            .map(|s| s.split_once(':').unwrap().0.trim())
            .collect();
        assert_eq!(interfaces, ["lo"]);
        assert!(advertise("Absent", "10.232.0.2:7491".parse().unwrap(), "http").is_err());
        let ad = advertise("Loopback", LISTEN, "http").unwrap();
        assert_eq!(
            discover().unwrap()["servers"],
            json!([{
                "name":"Loopback", "endpoint":"http://10.232.0.1:7491", "version":env!("CARGO_PKG_VERSION")
            }])
        );
        drop(ad);
        assert_eq!(discover().unwrap()["servers"], json!([]));
    }
}
