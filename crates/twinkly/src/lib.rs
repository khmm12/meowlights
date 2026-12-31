//! Opt-in Twinkly Gen II RGBW streaming and append-only storage.
pub mod bridge;
mod control;
pub mod discovery;
mod lease;
pub use lease::data_root;
pub mod library;
use anyhow::{Result, ensure};
use control::Control;
/// Controller returned HTTP 401. Authentication is renewed on the next mode poll.
pub use control::Expired as SessionExpired;
pub use control::MonitorLost;
use meowlights_core::Layout;
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    net::{Ipv4Addr, UdpSocket},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::Duration,
};

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Target {
    ip: Ipv4Addr,
    uid: String,
    code: String,
    fw: String,
    #[serde(deserialize_with = "required_playlist")]
    playlist: Option<String>,
    count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    udp_port: Option<u16>,
}

// Serde otherwise treats a missing Option field as explicit null.
fn required_playlist<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(d)
}

impl Target {
    fn parse(bytes: &[u8], count: usize) -> Result<Self> {
        let pin: Self = serde_json::from_slice(bytes)?;
        ensure!(
            pin.count == count
                && (2..=4096).contains(&count)
                && [&pin.uid, &pin.code, &pin.fw]
                    .iter()
                    .all(|v| !v.trim().is_empty())
                && pin.playlist.as_ref().is_none_or(|v| !v.trim().is_empty()),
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
/// Exclusive local owner. Acquisition is local only; keep the lease while idle,
/// too, since even a second login can invalidate a running sender's token.
pub struct Controller {
    _lease: lease::Lease,
    pin: Target,
    token: AtomicU64,
    session: control::Session,
}
impl Controller {
    pub fn acquire(config: &[u8], map: &Layout) -> Result<Self> {
        Self::acquire_count(config, map.leds())
    }
    /// Acquire a lease without requiring a layout, e.g. for bridge-only use.
    pub fn acquire_count(config: &[u8], count: usize) -> Result<Self> {
        let pin = Target::parse(config, count)?;
        let mut lease = lease::Lease::acquire(&pin)?;
        lease.clear()?;
        Ok(Self {
            _lease: lease,
            pin,
            token: AtomicU64::new(0),
            session: Default::default(),
        })
    }
    /// Count verified replacement logins, never the first login on a connection.
    pub fn connect_counted<'a>(&'a mut self, reauthentications: &'a AtomicU64) -> Connection<'a> {
        let mut connection = self.connect();
        connection.0.reauthentications = Some(reauthentications);
        connection
    }
    /// Hand off the same UID's exclusive lease without a gap between followers.
    pub fn rebind(self, config: &[u8], map: &Layout) -> Result<Self> {
        self.rebind_count(config, map.leds())
    }
    /// Hand off the same UID's lease without requiring a layout.
    pub fn rebind_count(mut self, config: &[u8], count: usize) -> Result<Self> {
        let pin = Target::parse(config, count)?;
        ensure!(
            pin.uid == self.pin.uid,
            "cannot transfer ownership to another controller"
        );
        if self.pin != pin {
            self.pin = pin;
            self.token = AtomicU64::new(0);
            self.session = Default::default();
        }
        Ok(self)
    }
    pub fn connect(&mut self) -> Connection<'_> {
        Connection(Control::new(&self.pin, &self.token, &mut self.session))
    }
}

/// The same authenticated control channel polls, takes over and monitors RT.
pub struct Connection<'a>(Control<'a>);

/// Expected interruptions for a supervisor. One-shot streams still report them.
#[derive(Debug)]
pub enum Yield {
    Override(String),
    Cancelled,
}
impl std::fmt::Display for Yield {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Override(_) => "controller override; yielded to external control",
            Self::Cancelled => "cancelled before playback",
        })
    }
}
impl std::error::Error for Yield {}

fn check_cancelled(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        return Err(Yield::Cancelled.into());
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub enum RtOwnership {
    Takeover,
    External,
}

/// A mode poll cannot establish whether the original selection was restored.
#[derive(Debug)]
pub struct ReleaseFailed;
impl std::fmt::Display for ReleaseFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("could not confirm release")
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
    Controller::acquire(config, map)?
        .connect()
        .stream(map, first, stop, pump)
}

impl Connection<'_> {
    pub fn attach(&mut self, bridge: std::sync::Arc<bridge::Bridge>) {
        self.0.bridge = Some(bridge);
    }

    pub fn mode(&mut self) -> Result<String> {
        self.0.poll_mode()
    }

    pub fn stream<T>(
        &mut self,
        map: &Layout,
        first: &[u8],
        stop: &AtomicBool,
        pump: impl FnOnce(&Sender<'_>) -> Result<T>,
    ) -> Result<T> {
        ensure!(
            first.len() == self.0.target.count * 4,
            "wrong initial frame size"
        );
        self.stream_inner(map, stop, || Ok(first), pump, RtOwnership::Takeover)
    }

    /// Sample the first frame after RT acquisition, immediately before sending it.
    pub fn stream_sampled<'frame, T>(
        &mut self,
        map: &Layout,
        first: impl FnOnce() -> &'frame [u8],
        stop: &AtomicBool,
        pump: impl FnOnce(&Sender<'_>) -> Result<T>,
    ) -> Result<T> {
        self.try_stream_sampled(map, || Ok(first()), stop, pump, RtOwnership::Takeover)
    }

    /// Stream while the controller is already in RT, without taking or restoring
    /// its mode or playlist selection.
    pub fn follow_rt_sampled<'frame, T>(
        &mut self,
        map: &Layout,
        first: impl FnOnce() -> &'frame [u8],
        stop: &AtomicBool,
        pump: impl FnOnce(&Sender<'_>) -> Result<T>,
    ) -> Result<T> {
        self.try_stream_sampled(map, || Ok(first()), stop, pump, RtOwnership::External)
    }

    /// Like `stream_sampled`, but a failed bootstrap must never send a frame.
    pub fn try_stream_sampled<'frame, T>(
        &mut self,
        map: &Layout,
        first: impl FnOnce() -> Result<&'frame [u8]>,
        stop: &AtomicBool,
        pump: impl FnOnce(&Sender<'_>) -> Result<T>,
        ownership: RtOwnership,
    ) -> Result<T> {
        let stride = self.0.target.count * 4;
        self.stream_inner(
            map,
            stop,
            || {
                let frame = std::panic::catch_unwind(std::panic::AssertUnwindSafe(first))
                    .map_err(|_| anyhow::anyhow!("initial frame sampler panicked"))?
                    .map_err(|e| anyhow::anyhow!("initial frame sampler: {e:#}"))?;
                ensure!(frame.len() == stride, "wrong initial frame size");
                Ok(frame)
            },
            pump,
            ownership,
        )
    }

    fn stream_inner<'frame, T>(
        &mut self,
        map: &Layout,
        stop: &AtomicBool,
        first: impl FnOnce() -> Result<&'frame [u8]>,
        pump: impl FnOnce(&Sender<'_>) -> Result<T>,
        ownership: RtOwnership,
    ) -> Result<T> {
        let control = &mut self.0;
        let pin = control.target;
        ensure!(
            map.leds() == pin.count,
            "layout LED count differs from controller pin"
        );
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect((pin.ip, pin.udp_port.unwrap_or(7777)))?;
        socket.set_write_timeout(Some(Duration::from_millis(200)))?;
        let sender = Sender {
            socket,
            token: control.token,
            stride: pin.count * 4,
        };
        let external = matches!(ownership, RtOwnership::External);
        let start = |control: &mut Control<'_>| {
            control.require("rt")?;
            check_cancelled(stop)?;
            let frame = first();
            check_cancelled(stop)?;
            let frame = frame?;
            // A late join can wait for a seek. A manual override during
            // sampling wins even if we originally requested RT ourselves.
            control.require("rt")?;
            check_cancelled(stop)?;
            control.first(frame)
        };
        let (prior, first_ack) = match ownership {
            RtOwnership::Takeover => {
                let prior = control.preflight(map, stop)?;
                // A rejected acquisition is not a lease on some other sender's RT mode.
                control.set("rt").map_err(|e| {
                    e.context("RT takeover not acknowledged; check controller mode")
                })?;
                (Some(prior), start(control))
            }
            RtOwnership::External => (None, control.start_follow_rt(map, stop, start)),
        };
        let result = (|| {
            first_ack?;
            if external {
                check_cancelled(stop)?;
            }
            control.require("rt")?;
            if external {
                check_cancelled(stop)?;
            }
            eprintln!("rt verified; first frame acknowledged");
            let done = AtomicBool::new(false);
            thread::scope(|inner| {
                let watcher = thread::Builder::new()
                    .name("meowlights-monitor".into())
                    .spawn_scoped(inner, || -> Result<()> {
                        let commands = control.bridge.clone();
                        let _serving = commands.as_ref().map(|b| b.serving());
                        while !done.load(Ordering::Acquire) {
                            let interval = Duration::from_millis(150);
                            if let Some(bridge) = &commands {
                                bridge.wait(control, interval);
                            } else {
                                thread::park_timeout(interval);
                            }
                            if done.load(Ordering::Acquire) {
                                break;
                            }
                            if let Err(e) = control.monitor_rt(&done, external) {
                                stop.store(true, Ordering::Release);
                                return Err(e.context("monitor failed"));
                            }
                        }
                        Ok(())
                    })?;
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pump(&sender)))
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
        let Some(prior) = prior else {
            return result;
        };
        // Once we observe another mode we never reacquire it, even if it flips
        // back to RT before the worker has finished shutting down.
        if matches!(
            result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<Yield>()),
            Some(Yield::Override(_))
        ) {
            return result;
        }
        if let Err(release) = control.release(&prior) {
            // A concurrent mode change can also reject the first frame or a
            // UDP packet. Preserve that observation (especially OFF) for the gate.
            if release.is::<Yield>() {
                return Err(release);
            }
            let error = match result {
                Err(e) if !e.is::<Yield>() => release.context(format!("playback: {e:#}")),
                _ => release,
            };
            return Err(error.context(ReleaseFailed));
        }
        eprintln!("playlist selection restored");
        result
    }
}
fn combine<T>(result: Result<T>, monitor: Result<()>) -> Result<T> {
    // Only the controller can report a mode change. A callback can return
    // any error (even a nested Yield), but cannot waive our release duty.
    let result = result.map_err(|e| {
        if e.is::<Yield>() {
            anyhow::anyhow!("playback callback: {e:#}")
        } else {
            e
        }
    });
    match (result, monitor) {
        (_, Err(e)) if e.is::<Yield>() => Err(e),
        (Err(play), Err(status)) => Err(play.context(format!("monitor: {status:#}"))),
        (_, Err(e)) => Err(e),
        (r, _) => r,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_requires_an_explicit_playlist_string_or_null() {
        let mut pin = serde_json::json!({"ip":"192.168.1.1","uid":"fixture","code":"TEST","fw":"test","count":2});
        assert!(Target::parse(pin.to_string().as_bytes(), 2).is_err());
        for value in [
            serde_json::json!(""),
            serde_json::json!(" \t"),
            serde_json::json!(1),
        ] {
            pin["playlist"] = value;
            assert!(Target::parse(pin.to_string().as_bytes(), 2).is_err());
        }
        pin["playlist"] = serde_json::Value::Null;
        assert!(
            Target::parse(pin.to_string().as_bytes(), 2)
                .unwrap()
                .playlist
                .is_none()
        );
        pin["playlist"] = serde_json::json!("Pinned");
        assert_eq!(
            Target::parse(pin.to_string().as_bytes(), 2)
                .unwrap()
                .playlist
                .as_deref(),
            Some("Pinned")
        );
    }

    #[test]
    fn callback_cannot_impersonate_a_controller_override() {
        for monitor in [Ok(()), Err(anyhow::anyhow!("poll"))] {
            let pump = anyhow::Error::new(Yield::Override("off".into())).context("callback");
            let err = combine::<()>(Err(pump), monitor).unwrap_err();
            assert!(!err.is::<Yield>());
            assert!(format!("{err:#}").contains("callback"));
        }
    }

    #[test]
    fn observed_override_survives_context_and_simultaneous_send_error() {
        let override_error =
            anyhow::Error::new(Yield::Override("off".into())).context("monitor failed");
        let error = combine::<()>(Err(anyhow::anyhow!("udp")), Err(override_error)).unwrap_err();
        assert!(matches!(error.downcast::<Yield>(), Ok(Yield::Override(mode)) if mode == "off"));
    }

    #[test]
    fn dual_failure_keeps_both_causes() {
        let error =
            combine::<()>(Err(anyhow::anyhow!("udp")), Err(anyhow::anyhow!("poll"))).unwrap_err();
        let msg = format!("{error:#}");
        assert!(msg.contains("poll") && msg.contains("udp"));
    }
}
