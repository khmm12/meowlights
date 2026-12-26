//! Opt-in Twinkly Gen II RGBW streaming and append-only storage.
mod control;
mod lease;
pub mod library;
use anyhow::{Result, ensure};
use control::Control;
use meowlights_core::Layout;
use serde::Deserialize;
use std::{
    net::{Ipv4Addr, UdpSocket},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    ip: Ipv4Addr,
    uid: String,
    code: String,
    fw: String,
    playlist: String,
    count: usize,
    http_port: Option<u16>,
    udp_port: Option<u16>,
}
impl Target {
    fn parse(bytes: &[u8], count: usize) -> Result<Self> {
        let pin: Self = serde_json::from_slice(bytes)?;
        ensure!(
            pin.count == count
                && (2..=4096).contains(&count)
                && [&pin.uid, &pin.code, &pin.fw, &pin.playlist]
                    .iter()
                    .all(|v| !v.trim().is_empty()),
            "invalid controller pin"
        );
        ensure!(
            (pin.ip.is_private() && pin.http_port.is_none() && pin.udp_port.is_none())
                || (pin.ip.is_loopback()
                    && pin.http_port.is_some_and(|p| p > 1023)
                    && pin.udp_port.is_some_and(|p| p > 1023)),
            "use a private IPv4 address; port overrides only for loopback fixtures"
        );
        Ok(pin)
    }
}

pub struct Sender<'a> {
    socket: UdpSocket,
    token: &'a AtomicU64,
    stride: usize,
}
impl Sender<'_> {
    pub fn send(&self, frame: &[u8]) -> Result<()> {
        ensure!(frame.len() == self.stride, "wrong wire frame size");
        let mut buf = [0_u8; 912];
        buf[0] = 3;
        buf[1..9].copy_from_slice(&self.token.load(Ordering::Acquire).to_ne_bytes());
        for (i, payload) in frame.chunks(900).enumerate() {
            buf[11] = i as u8;
            let len = 12 + payload.len();
            buf[12..len].copy_from_slice(payload);
            ensure!(self.socket.send(&buf[..len])? == len, "short UDP write");
        }
        Ok(())
    }
}
/// A verified first frame precedes the playback clock. Control I/O stays on its own thread.
pub fn stream<T>(
    config: &[u8],
    map: &Layout,
    first: &[u8],
    stop: &AtomicBool,
    pump: impl FnOnce(&Sender<'_>) -> Result<T>,
) -> Result<T> {
    let pin = Target::parse(config, map.leds())?;
    let mut lease = lease::Lease::acquire(&pin)?;
    lease.clear()?;
    ensure!(first.len() == pin.count * 4, "wrong initial frame size");
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect((pin.ip, pin.udp_port.unwrap_or(7777)))?;
    socket.set_write_timeout(Some(Duration::from_millis(200)))?;
    let token = AtomicU64::new(0);
    let mut control = Control::new(&pin, &token);
    let prior = control.preflight(map)?;
    ensure!(!stop.load(Ordering::Relaxed), "cancelled before takeover");
    let sender = Sender {
        socket,
        token: &token,
        stride: first.len(),
    };
    let mut manual = false;
    // A rejected acquisition is not a lease on some other sender's RT mode.
    control
        .set("rt")
        .map_err(|e| e.context("RT takeover not acknowledged; check controller mode"))?;
    let result = (|| {
        control.require("rt")?;
        control.first(first)?;
        control.require("rt")?;
        eprintln!("rt verified; first frame acknowledged");
        let done = AtomicBool::new(false);
        thread::scope(|inner| {
            let watcher = inner.spawn(|| -> Result<()> {
                while !done.load(Ordering::Acquire) {
                    thread::park_timeout(Duration::from_millis(500));
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                    match control.mode() {
                        Ok(m) if m == "rt" => (),
                        Ok(_) => {
                            manual = true;
                            stop.store(true, Ordering::Release);
                            anyhow::bail!("controller override; released without writes")
                        }
                        Err(e) => {
                            stop.store(true, Ordering::Release);
                            return Err(e.context("monitor failed"));
                        }
                    }
                }
                Ok(())
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pump(&sender)))
                .map_err(|_| anyhow::anyhow!("playback panicked"))
                .and_then(|v| v);
            done.store(true, Ordering::Release);
            watcher.thread().unpark();
            let monitor = watcher
                .join()
                .map_err(|_| anyhow::anyhow!("control monitor failed"))
                .and_then(|v| v);
            combine(result, monitor)
        })
    })();
    if !manual {
        if let Err(release) = control.release(&prior) {
            match result {
                Err(e) => return Err(e.context(format!("could not confirm release: {release:#}"))),
                Ok(_) => return Err(release.context("could not confirm release")),
            }
        }
        eprintln!("playlist selection restored");
    }
    result
}
fn combine<T>(result: Result<T>, monitor: Result<()>) -> Result<T> {
    match (result, monitor) {
        (Err(play), Err(status)) => Err(play.context(format!("monitor: {status:#}"))),
        (_, Err(e)) => Err(e),
        (r, _) => r,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dual_failure_keeps_both_causes() {
        let error =
            combine::<()>(Err(anyhow::anyhow!("udp")), Err(anyhow::anyhow!("poll"))).unwrap_err();
        let msg = format!("{error:#}");
        assert!(msg.contains("poll") && msg.contains("udp"));
    }
}
