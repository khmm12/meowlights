//! One HTTP owner. Only reads retry on 401. Never expose response bodies or tokens.
use super::Target;
use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_core::Layout;
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

pub(crate) struct Control<'a> {
    target: &'a Target,
    base: String,
    http: ureq::Agent,
    header: String,
    token: &'a AtomicU64,
}
#[derive(Debug)]
struct Expired;
impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session expired")
    }
}
impl std::error::Error for Expired {}
impl<'a> Control<'a> {
    pub fn new(target: &'a Target, token: &'a AtomicU64) -> Self {
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_millis(1800)))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            http,
            base: format!(
                "http://{}:{}/xled/v1/",
                target.ip,
                target.http_port.unwrap_or(80)
            ),
            target,
            header: String::new(),
            token,
        }
    }
    fn request(&self, path: &str, body: Option<&[u8]>, token: &str) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let result = if let Some(bytes) = body {
            let mut req = self.http.post(&url).header(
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
            if path == "movies/full" {
                req = req
                    .config()
                    .timeout_global(Some(Duration::from_secs(30)))
                    .build();
            }
            req.send(bytes)
        } else {
            let mut req = self.http.get(&url);
            if !token.is_empty() {
                req = req.header("X-Auth-Token", token);
            }
            req.call()
        };
        let mut r = result.map_err(|_| anyhow::anyhow!("{path}: control request failed"))?;
        if r.status() == 401 {
            return Err(Expired.into());
        }
        ensure!(r.status() == 200, "{path}: HTTP {}", r.status());
        let bytes = r.body_mut().with_config().limit(4 << 20).read_to_vec()?;
        let v: Value = serde_json::from_slice(&bytes).context("invalid controller JSON")?;
        ensure!(
            v.is_object() && ((body.is_none() && v.get("code").is_none()) || v["code"] == 1000),
            "{path}: missing or negative acknowledgment"
        );
        Ok(v)
    }
    pub fn login(&mut self) -> Result<()> {
        let mut rnd = [0; 32];
        getrandom::fill(&mut rnd).map_err(|_| anyhow::anyhow!("no OS randomness"))?;
        let challenge = json!({"challenge":B64.encode(rnd)});
        let v = self.request("login", Some(challenge.to_string().as_bytes()), "")?;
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
        self.request("verify", Some(confirm.to_string().as_bytes()), header)?;
        self.header = header.to_owned();
        self.token
            .store(u64::from_ne_bytes(token), Ordering::Release);
        Ok(())
    }
    pub fn write(&self, path: &str, data: &[u8]) -> Result<Value> {
        self.request(path, Some(data), &self.header)
    }
    pub fn get(&mut self, path: &str) -> Result<Value> {
        match self.request(path, None, &self.header) {
            Err(e) if e.is::<Expired>() => {
                self.identity()?;
                self.login()?;
                self.request(path, None, &self.header)
            }
            r => r,
        }
    }
    pub fn identity(&self) -> Result<()> {
        self.gestalt().map(|_| ())
    }
    pub fn gestalt(&self) -> Result<Value> {
        let g = self.request("gestalt", None, "")?;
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
    pub fn mode(&mut self) -> Result<String> {
        Ok(self.get("led/mode")?["mode"]
            .as_str()
            .filter(|m| !m.is_empty())
            .context("missing mode")?
            .to_owned())
    }
    pub fn require(&mut self, expected: &str) -> Result<()> {
        ensure!(
            self.mode()? == expected,
            "expected {expected}; yielding to controller"
        );
        Ok(())
    }
    pub fn set(&self, mode: &str) -> Result<()> {
        self.request(
            "led/mode",
            Some(json!({"mode":mode}).to_string().as_bytes()),
            &self.header,
        )?;
        Ok(())
    }
    pub fn first(&self, frame: &[u8]) -> Result<()> {
        self.request("led/rt/frame", Some(frame), &self.header)?;
        Ok(())
    }
    fn playlist(&mut self) -> Result<()> {
        let p = self.get("playlist")?;
        ensure!(
            p["unique_id"] == self.target.playlist
                && p["entries"].as_array().is_some_and(|e| !e.is_empty()),
            "fallback playlist mismatch"
        );
        Ok(())
    }
    pub fn preflight(&mut self, map: &Layout) -> Result<Value> {
        self.identity()?;
        self.login()?;
        self.require("playlist")?;
        self.check_map(map)?;
        self.playlist()?;
        let current = self.get("playlist/current")?;
        ensure!(
            current["id"].as_u64().is_some()
                && current["unique_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()),
            "missing playlist selection"
        );
        self.require("playlist")?;
        Ok(current)
    }
    pub fn check_map(&mut self, map: &Layout) -> Result<()> {
        ensure!(
            self.get("fw/version")?["version"] == self.target.fw,
            "firmware mismatch"
        );
        for _ in 0..2 {
            let live = Layout::parse(&serde_json::to_vec(&self.get("led/layout/full")?)?)?;
            ensure!(
                live.volume() == map.volume() && live.physical_points().eq(map.physical_points()),
                "ordered layout mismatch"
            );
        }
        Ok(())
    }
    pub fn release(&mut self, prior: &Value) -> Result<()> {
        self.identity()?;
        self.playlist()?;
        self.require("rt")?;
        self.set("playlist")?;
        self.require("playlist")?;
        if self.get("playlist/current")?["unique_id"] != prior["unique_id"] {
            self.playlist()?;
            self.require("playlist")?;
            self.request(
                "playlist/current",
                Some(json!({"id":prior["id"]}).to_string().as_bytes()),
                &self.header,
            )?;
            ensure!(
                self.get("playlist/current")?["unique_id"] == prior["unique_id"],
                "could not restore playlist selection"
            );
        }
        self.require("playlist")
    }
}
