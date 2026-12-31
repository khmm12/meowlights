//! One HTTP owner. Only reads retry on 401. Never expose response bodies or tokens.
use super::{RtOwnership, Target, Yield, check_cancelled};
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_core::Layout;
use serde_json::{Value, json};
use std::{
    net::Ipv4Addr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// Authentication belongs to the lease, including between playback workers.
#[derive(Default)]
pub(super) struct Session {
    header: String,
    authenticated_once: bool,
}

pub(crate) struct Control<'a> {
    pub(super) target: &'a Target,
    http: Http,
    session: &'a mut Session,
    pub(super) bridge: Option<std::sync::Arc<crate::bridge::Bridge>>,
    refresh_on_expiry: bool,
    pub(super) reauthentications: Option<&'a AtomicU64>,
    pub(super) token: &'a AtomicU64,
}
#[derive(Debug)]
pub struct Expired;
impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session expired")
    }
}
impl std::error::Error for Expired {}
#[derive(Debug)]
pub(super) struct HttpStatus {
    pub(super) status: u16,
    path: String,
}
impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: HTTP {}", self.path, self.status)
    }
}
impl std::error::Error for HttpStatus {}

// Keep transport errors distinguishable without exposing URLs, headers or bodies.
#[derive(Debug)]
struct Transient(String);
impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
fn sanitized(err: ureq::Error, message: String) -> anyhow::Error {
    match err {
        ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed => {
            anyhow::Error::msg(Transient(message))
        }
        _ => anyhow::Error::msg(message),
    }
}
/// Only an established external RT stream that lost its mode monitor can
/// restart on a fresh RT observation without an intervening mode change.
#[derive(Debug)]
pub struct MonitorLost;
impl std::fmt::Display for MonitorLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RT mode unavailable for 10s")
    }
}

pub(super) struct Http {
    base: String,
    agent: ureq::Agent,
    timeout: Duration,
    monitor_deadline: Option<Instant>,
}
impl Http {
    pub(super) fn new(ip: Ipv4Addr, port: u16, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            timeout,
            monitor_deadline: None,
            base: format!("http://{ip}:{port}/xled/v1/"),
        }
    }
    pub(super) fn request(&self, path: &str, body: Option<&[u8]>, token: &str) -> Result<Value> {
        let timeout = if body.is_some() && path == "movies/full" {
            Duration::from_secs(30)
        } else {
            self.timeout
        };
        self.exchange(path, body, token, timeout)
    }
    fn exchange(
        &self,
        path: &str,
        body: Option<&[u8]>,
        token: &str,
        timeout: Duration,
    ) -> Result<Value> {
        // All requests share the same owner. Bound bridge and renewal I/O too,
        // including a POST issued just before the retry window closes.
        let timeout = if let Some(deadline) = self.monitor_deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), MonitorLost);
            timeout.min(left)
        } else {
            timeout
        };
        let url = format!("{}{path}", self.base);
        let result = if let Some(bytes) = body {
            let mut req = self.agent.post(&url).header(
                "Content-Type",
                if matches!(path, "led/rt/frame" | "movies/full") {
                    "application/octet-stream"
                } else {
                    "application/json"
                },
            );
            if !token.is_empty() {
                req = req.header("X-Auth-Token", token);
            }
            req.config()
                .timeout_global(Some(timeout))
                .build()
                .send(bytes)
        } else {
            let mut req = self.agent.get(&url);
            if !token.is_empty() {
                req = req.header("X-Auth-Token", token);
            }
            req.config().timeout_global(Some(timeout)).build().call()
        };
        let mut r =
            result.map_err(|err| sanitized(err, format!("{path}: control request failed")))?;
        if r.status() == 401 {
            return Err(Expired.into());
        }
        if matches!(r.status().as_u16(), 408 | 502..=504) {
            return Err(anyhow::Error::msg(Transient(format!(
                "{path}: HTTP {}",
                r.status()
            ))));
        }
        ensure!(
            r.status() == 200,
            HttpStatus {
                status: r.status().as_u16(),
                path: path.to_owned(),
            }
        );
        let limit = if path == "gestalt" { 64 << 10 } else { 4 << 20 };
        let bytes = r
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|err| sanitized(err, format!("{path}: could not read control response")))?;
        let v: Value = serde_json::from_slice(&bytes).context("invalid controller JSON")?;
        ensure!(
            v.is_object() && ((body.is_none() && v.get("code").is_none()) || v["code"] == 1000),
            "{path}: missing or negative acknowledgment"
        );
        Ok(v)
    }
}
impl<'a> Control<'a> {
    pub fn new(target: &'a Target, token: &'a AtomicU64, session: &'a mut Session) -> Self {
        Self {
            http: Http::new(
                target.ip,
                target.http_port.unwrap_or(80),
                Duration::from_millis(1800),
            ),
            target,
            session,
            bridge: None,
            refresh_on_expiry: true,
            reauthentications: None,
            token,
        }
    }
    pub fn login(&mut self) -> Result<()> {
        let mut rnd = [0; 32];
        getrandom::fill(&mut rnd).map_err(|_| anyhow::anyhow!("no OS randomness"))?;
        let challenge = json!({"challenge":B64.encode(rnd)});
        let v = self
            .http
            .request("login", Some(challenge.to_string().as_bytes()), "")?;
        let header = v["authentication_token"]
            .as_str()
            .context("missing token")?;
        let token: [u8; 8] = B64
            .decode(header)
            .ok()
            .and_then(|b| b.try_into().ok())
            .context("invalid session")?;
        let reply = v["challenge-response"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing response")?;
        let confirm = json!({"challenge-response":reply});
        self.http
            .request("verify", Some(confirm.to_string().as_bytes()), header)?;
        if self.session.authenticated_once
            && let Some(counter) = self.reauthentications
        {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        self.session.authenticated_once = true;
        self.session.header = header.to_owned();
        self.token
            .store(u64::from_ne_bytes(token), Ordering::Release);
        Ok(())
    }
    pub(super) fn bridge_write(&mut self, path: &str, body: &Value) -> Result<Value> {
        let result = self.write(path, &serde_json::to_vec(body)?);
        if result.as_ref().is_err_and(|e| e.is::<Expired>()) {
            self.session.header.clear();
        }
        result
    }
    pub fn write(&self, path: &str, data: &[u8]) -> Result<Value> {
        self.http.request(path, Some(data), &self.session.header)
    }
    /// Enrollment reads use the current session only: expiry never triggers a login.
    pub(super) fn get_once(&self, path: &str) -> Result<Value> {
        self.http.request(path, None, &self.session.header)
    }
    pub fn get(&mut self, path: &str) -> Result<Value> {
        self.read_with_refresh(|c| c.get_once(path))
    }
    fn read_with_refresh<T>(&mut self, mut read: impl FnMut(&mut Self) -> Result<T>) -> Result<T> {
        match read(self) {
            Err(e) if e.is::<Expired>() => {
                self.session.header.clear();
                if !self.refresh_on_expiry {
                    return Err(e);
                }
                self.identity()?;
                self.login()?;
                read(self)
            }
            r => r,
        }
    }
    // One budget per mode check, even across a token rotation. Restrict retries
    // to the GET itself: never replay authentication, preflight or writes.
    pub fn monitor_rt(&mut self, done: &AtomicBool, external: bool) -> Result<()> {
        const GET: Duration = Duration::from_millis(1100);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut backoff = Duration::from_millis(100);
        let mut retried = false;
        self.http.monitor_deadline = external.then_some(deadline);
        let result = self.read_with_refresh(|c| {
            loop {
                let error = match c.http.exchange("led/mode", None, &c.session.header, GET) {
                    Ok(response) => return require_mode(parse_mode(&response)?, "rt"),
                    Err(e) if e.is::<Transient>() => e,
                    Err(e) => return Err(e),
                };
                if external {
                    // Keep the command queue responsive during backoff. A mode
                    // command wakes the owner early for immediate readback.
                    let delay = backoff.min(deadline.saturating_duration_since(Instant::now()));
                    if let Some(bridge) = c.bridge.clone() {
                        bridge.wait(c, delay);
                    } else {
                        std::thread::park_timeout(delay);
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(1));
                } else if !retried {
                    // Takeover retains its short retry and playlist release policy.
                    std::thread::park_timeout(backoff);
                } else {
                    return Err(error);
                }
                if done.load(Ordering::Acquire) {
                    return Ok(());
                }
                if external && Instant::now() >= deadline {
                    return Err(error);
                }
                retried = true;
            }
        });
        self.http.monitor_deadline = None;
        match result {
            Err(e) if external && e.is::<Transient>() && Instant::now() >= deadline => {
                Err(e.context(MonitorLost))
            }
            other => other,
        }
    }
    pub fn identity(&self) -> Result<()> {
        self.gestalt().map(|_| ())
    }
    pub fn gestalt(&self) -> Result<Value> {
        let g = self.http.request("gestalt", None, "")?;
        let pin = self.target;
        ensure!(
            g["uuid"] == pin.uid
                && g["product_code"] == pin.code
                && g["number_of_led"] == pin.count
                && g["bytes_per_led"] == 4
                && g["led_profile"] == "RGBW",
            "device identity or RGBW profile mismatch"
        );
        Ok(g)
    }
    // Surface expiry to the follower. Only it can decide whether a fresh
    // poll is still timely. Never silently retry a preflight read.
    // One-shot streams and library operations don't poll and may refresh.
    pub fn poll_mode(&mut self) -> Result<String> {
        self.refresh_on_expiry = false;
        self.ensure_login()?;
        self.mode()
    }
    pub(super) fn ensure_login(&mut self) -> Result<()> {
        if self.session.header.is_empty() {
            self.identity()?;
            self.login()?;
        }
        Ok(())
    }
    pub fn mode(&mut self) -> Result<String> {
        parse_mode(&self.get("led/mode")?)
    }
    pub fn require(&mut self, expected: &str) -> Result<()> {
        require_mode(self.mode()?, expected)
    }
    pub fn set(&self, mode: &str) -> Result<()> {
        self.write("led/mode", json!({"mode":mode}).to_string().as_bytes())?;
        Ok(())
    }
    pub fn first(&self, frame: &[u8]) -> Result<()> {
        self.write("led/rt/frame", frame)?;
        Ok(())
    }
    fn playlist(&mut self) -> Result<Playlist> {
        Playlist::parse(self.get("playlist")?, self.target.playlist.as_deref())
    }
    pub fn preflight(&mut self, map: &Layout, stop: &AtomicBool) -> Result<Fallback> {
        self.verify_preflight(map, stop, RtOwnership::Takeover)?;
        let playlist = self.playlist()?;
        let current = self.get("playlist/current")?;
        let prior = Fallback::new(playlist, &current)?;
        check_cancelled(stop)?;
        self.require("playlist")?;
        check_cancelled(stop)?;
        // After preflight the RT monitor may rotate the UDP token in place.
        self.refresh_on_expiry = true;
        Ok(prior)
    }

    pub(super) fn start_follow_rt(
        &mut self,
        map: &Layout,
        stop: &AtomicBool,
        start: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        // A session break invalidates permission to follow observed RT. Only
        // after the first frame is acknowledged may the monitor refresh it.
        let refresh = std::mem::replace(&mut self.refresh_on_expiry, false);
        let result = self
            .verify_preflight(map, stop, RtOwnership::External)
            .and_then(|()| start(self));
        self.refresh_on_expiry = result.is_ok() || refresh;
        result
    }

    fn verify_preflight(
        &mut self,
        map: &Layout,
        stop: &AtomicBool,
        ownership: RtOwnership,
    ) -> Result<()> {
        let (expected, map_stop) = match ownership {
            RtOwnership::Takeover => ("playlist", None),
            RtOwnership::External => ("rt", Some(stop)),
        };
        check_cancelled(stop)?;
        self.identity()?;
        check_cancelled(stop)?;
        if self.session.header.is_empty() {
            self.login()?;
        }
        if map_stop.is_some() {
            check_cancelled(stop)?;
        }
        self.require(expected)?;
        check_cancelled(stop)?;
        self.verify_map(map, map_stop)?;
        check_cancelled(stop)
    }

    pub fn check_map(&mut self, map: &Layout) -> Result<()> {
        self.verify_map(map, None)
    }

    fn verify_map(&mut self, map: &Layout, stop: Option<&AtomicBool>) -> Result<()> {
        ensure!(
            self.get("fw/version")?["version"] == self.target.fw,
            "firmware mismatch"
        );
        for _ in 0..2 {
            if let Some(stop) = stop {
                check_cancelled(stop)?;
            }
            let live = Layout::parse(&serde_json::to_vec(&self.get("led/layout/full")?)?)?;
            ensure!(
                live.surface() == map.surface() && live.physical_points().eq(map.physical_points()),
                "ordered layout mismatch"
            );
        }
        Ok(())
    }
    pub fn release(&mut self, prior: &Fallback) -> Result<()> {
        self.identity()?;
        self.require("rt")?;
        prior.playlist.confirm(&self.playlist()?)?;
        self.require("rt")?;
        self.set("playlist")?;
        // Staying in RT is not a successful handoff or a manual override.
        let after = self.mode()?;
        ensure!(after != "rt", "controller still in RT after release");
        if after != "playlist" {
            return Err(Yield::Override(after).into());
        }
        if !prior.selected(&self.get("playlist/current")?)? {
            prior.playlist.confirm(&self.playlist()?)?;
            self.require("playlist")?;
            self.write(
                "playlist/current",
                json!({"id":prior.id}).to_string().as_bytes(),
            )?;
            ensure!(
                prior.selected(&self.get("playlist/current")?)?,
                "could not restore playlist selection"
            );
        }
        self.require("playlist")
    }
}

fn require_mode(mode: String, expected: &str) -> Result<()> {
    if mode != expected {
        return Err(Yield::Override(mode).into());
    }
    Ok(())
}

fn parse_mode(response: &Value) -> Result<String> {
    Ok(response["mode"]
        .as_str()
        .filter(|m| {
            (1..=32).contains(&m.len()) && m.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        })
        .context("missing or malformed mode")?
        .to_owned())
}

struct Playlist {
    uid: String,
    entries: Vec<Value>,
}
impl Playlist {
    fn parse(mut response: Value, pinned: Option<&str>) -> Result<Self> {
        fn valid_id(id: &Value) -> Option<&str> {
            id.as_str().filter(|s| {
                s.len() <= 128 && !s.trim().is_empty() && !s.chars().any(char::is_control)
            })
        }

        let uid = match pinned {
            Some(uid) if response["unique_id"] == uid => uid,
            Some(_) => anyhow::bail!("fallback playlist mismatch"),
            None => valid_id(&response["unique_id"]).context("missing fallback playlist ID")?,
        }
        .to_owned();
        let Value::Array(entries) = response["entries"].take() else {
            anyhow::bail!("fallback playlist mismatch: expected a nonempty entries array");
        };
        ensure!(
            !entries.is_empty(),
            "fallback playlist mismatch: empty entries array"
        );
        // An explicitly pinned playlist retains its old validation and exact UUID check.
        // Without a pin, only a fully identifiable live playlist is safe to take over.
        ensure!(
            pinned.is_some() || entries.iter().all(|e| valid_id(&e["unique_id"]).is_some()),
            "invalid fallback playlist entry ID"
        );
        Ok(Self { uid, entries })
    }

    fn confirm(&self, live: &Self) -> Result<()> {
        ensure!(self.uid == live.uid, "fallback playlist UUID changed");
        ensure!(self.entries == live.entries, "fallback entries changed");
        Ok(())
    }
}

// A numeric selection is only meaningful in its original ordered playlist.
pub(super) struct Fallback {
    playlist: Playlist,
    id: usize,
}
impl Fallback {
    fn index(entries: &[Value], current: &Value) -> Result<usize> {
        let id = current["id"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .context("missing playlist index")?;
        let uid = current["unique_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("missing playlist selection")?;
        ensure!(
            entries.get(id).is_some_and(|e| e["unique_id"] == uid),
            "unknown playlist selection"
        );
        Ok(id)
    }
    fn new(playlist: Playlist, current: &Value) -> Result<Self> {
        let id = Self::index(&playlist.entries, current)?;
        Ok(Self { playlist, id })
    }
    fn selected(&self, current: &Value) -> Result<bool> {
        Ok(Self::index(&self.playlist.entries, current)? == self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_budget_bounds_nested_reads_and_writes() {
        // A listening socket with no responder stalls both verbs. Neither a
        // bridge read nor a renewal POST may borrow a fresh device timeout.
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut http = Http::new(Ipv4Addr::LOCALHOST, port, Duration::from_secs(2));
        for (path, body) in [("gestalt", None), ("login", Some(b"{}".as_slice()))] {
            let start = Instant::now();
            http.monitor_deadline = Some(start + Duration::from_millis(100));
            let error = http.request(path, body, "").unwrap_err();
            assert!(error.is::<Transient>());
            assert!(start.elapsed() < Duration::from_secs(1));
        }
        http.monitor_deadline = Some(Instant::now());
        let err = http.request("verify", Some(b"{}"), "").unwrap_err();
        assert!(err.is::<MonitorLost>());
    }

    #[test]
    fn selection_is_bound_to_the_entry_not_just_the_movie() {
        let response =
            json!({"unique_id":"list", "entries":[{"unique_id":"a"}, {"unique_id":"a"}]});
        let selected = json!({"id":1,"unique_id":"a"});
        let fallback =
            Fallback::new(Playlist::parse(response.clone(), None).unwrap(), &selected).unwrap();
        assert!(fallback.selected(&selected).unwrap());
        assert!(!fallback.selected(&json!({"id":0,"unique_id":"a"})).unwrap());
        assert!(fallback.selected(&json!({"id":2,"unique_id":"a"})).is_err());
        assert!(fallback.selected(&json!({"id":0})).is_err());
        assert!(
            Fallback::new(
                Playlist::parse(response, None).unwrap(),
                &json!({"id":1,"unique_id":"b"})
            )
            .is_err()
        );
    }

    #[test]
    fn unpinned_takeover_requires_an_identifiable_playlist_and_every_entry_id() {
        for invalid in [
            json!({"entries":[{"unique_id":"movie"}]}),
            json!({"unique_id":" ", "entries":[{"unique_id":"movie"}]}),
            json!({"unique_id":"list"}),
            json!({"unique_id":"list", "entries":[]}),
            json!({"unique_id":"list", "entries":{"unique_id":"movie"}}),
            json!({"unique_id":"list", "entries":[{"unique_id":"movie"},{}]}),
            json!({"unique_id":"list", "entries":[{"unique_id":"movie"},{"unique_id":" "}]}),
            json!({"unique_id":"list", "entries":[{"unique_id":42}]}),
        ] {
            assert!(Playlist::parse(invalid, None).is_err());
        }
        let response = json!({"unique_id":"List", "entries":[{"unique_id":"movie"}]});
        for mismatch in ["list", "List ", "other"] {
            assert!(Playlist::parse(response.clone(), Some(mismatch)).is_err());
        }
        assert!(Playlist::parse(response, Some("List")).is_ok());
    }
}
