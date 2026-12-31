//! Authenticated light control. A grant authorizes controller identities, not
//! YAML names or IP addresses. Never take a second login behind the owner.
use crate::{Output, Service, auth};
use axum::http::StatusCode as Code;
use meowlights_config::Follow;
use meowlights_twinkly::{
    Controller,
    bridge::{Command, Property},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

const BUSY: Code = Code::SERVICE_UNAVAILABLE;
const BAD: Code = Code::BAD_REQUEST;
const STALE: Code = Code::CONFLICT;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Off,
    Effect,
    Color,
    Rt,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Effect => "effect",
            Self::Color => "color",
            Self::Rt => "rt",
        }
    }
}

// Treat explicit null as a malformed command, not omission of a constraint.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    device_id: String,
    instance: String,
    #[serde(default, deserialize_with = "present")]
    expected_on: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    mode: Option<Mode>,
    #[serde(default, deserialize_with = "present")]
    brightness: Option<u8>,
    #[serde(default, deserialize_with = "present")]
    rgbw: Option<[u8; 4]>,
}
impl Change {
    fn validate(&self) -> Result<(), Code> {
        if self.brightness.is_some_and(|b| !(1..=100).contains(&b))
            || self.rgbw.is_some() && self.mode != Some(Mode::Color)
            || self.mode == Some(Mode::Off) && self.brightness.is_some()
            || self.mode.is_none() && self.brightness.is_none()
        {
            return Err(BAD);
        }
        Ok(())
    }
}

impl Output {
    pub(super) fn light_scope(&self, state: &Path, grant: &str) -> Result<String, Code> {
        let pin = self
            .deck
            .device
            .as_deref()
            .filter(|_| self.id.is_some())
            .ok_or(Code::FORBIDDEN)?;
        let uid =
            Controller::pinned_uid(pin, self.deck.target.leds()).map_err(|_| Code::FORBIDDEN)?;
        if !auth::light_access(state, grant, &uid) {
            return Err(Code::FORBIDDEN);
        }
        Ok(uid)
    }
    fn show_ready(&self) -> bool {
        self.deck.follow == Some(Follow::Rt)
            && self.deck.approved.len() == 1
            && self.deck.target.geometry().is_some()
    }
}

struct Light {
    output: Arc<Output>,
    uid: String,
    service: Arc<Service>,
    grant: String,
}
impl Light {
    // Monitoring and YAML reconciliation briefly borrow the same player.
    // Wait for that lock, not for a second attempt at any device operation.
    async fn with_player<T>(&self, f: impl FnOnce(&mut crate::Player) -> T) -> Result<T, Code> {
        timeout(Duration::from_millis(750), async {
            loop {
                if self.service.shutdown.load(Ordering::Acquire) {
                    return Err(BUSY);
                }
                if let Ok(mut player) = self.output.player.try_lock() {
                    return Ok(f(&mut player));
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| BUSY)?
    }
    async fn open(&self) -> Result<(), Code> {
        self.with_player(|p| p.touch_light(&self.output.deck))
            .await?
            .map_err(|_| BUSY)
    }
    async fn status(&self) -> Result<Value, Code> {
        self.with_player(|player| {
            let mut status = player.status();
            if player.draining() {
                status["following"] = json!(false);
                status["revision"] = Value::Null;
            }
            status
        })
        .await
    }
    async fn command(&self, command: Command) -> Result<Value, Code> {
        let service = Arc::downgrade(&self.service);
        let grant = self.grant.clone();
        let uid = self.uid.clone();
        crate::commands::controller_command(
            || Ok(Some(self.output.clone())),
            command,
            move || {
                service.upgrade().is_some_and(|svc| {
                    !svc.shutdown.load(Ordering::Acquire)
                        && auth::light_access(&svc.state, &grant, &uid)
                })
            },
        )
        .await
    }
    async fn read(&self, property: Property) -> Result<Value, Code> {
        self.command(Command::Read(property)).await
    }
    async fn mode(&self) -> Result<String, Code> {
        self.read(Property::Mode).await?["mode"]
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 32
                    && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
            .map(str::to_owned)
            .ok_or(Code::BAD_GATEWAY)
    }
    async fn observe(&self) -> Result<Value, Code> {
        self.open().await?;
        let mode = self.mode().await?;
        let observed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| BUSY)?
            .as_secs();
        let brightness = self.brightness().await;
        let rgbw = self.color().await;
        Ok(
            json!({"available":true,"mode":mode,"brightness":brightness,"rgbw":rgbw,"observed_at":observed_at}),
        )
    }
    async fn brightness(&self) -> Option<u64> {
        self.read(Property::Brightness)
            .await
            .ok()
            .and_then(|b| b["value"].as_u64())
            .filter(|v| (1..=100).contains(v))
    }
    async fn color(&self) -> Option<[u8; 4]> {
        self.read(Property::Color).await.ok().and_then(|c| {
            #[derive(Deserialize)]
            struct Color {
                red: u8,
                green: u8,
                blue: u8,
                #[serde(default)]
                white: u8,
            }
            serde_json::from_value::<Color>(c)
                .ok()
                .map(|c| [c.red, c.green, c.blue, c.white])
        })
    }
    async fn snapshot(self) -> Value {
        let mut view = match timeout(Duration::from_secs(8), self.observe()).await {
            Ok(Ok(view)) => view,
            _ => {
                json!({"available":false,"mode":null,"brightness":null,"rgbw":null,"observed_at":null})
            }
        };
        let output = &self.output;
        // A concurrent stop may be joining a slow worker. Do not block the
        // async runtime (or report a stale success) while it holds this lock.
        let status = match self.status().await {
            Ok(status) => status,
            Err(_) => {
                view = json!({"available":false,"mode":null,"brightness":null,"rgbw":null,"observed_at":null});
                json!({"state":"stopping"})
            }
        };
        let effects = status["revision"]
            .as_str()
            .and_then(|r| output.deck.approved.get(r))
            .map(|p| p.snapshot.effect_names())
            .unwrap_or_default();
        view["id"] = json!(output.id);
        view["device_id"] = json!(self.uid);
        view["instance"] = json!(output.deck.instance);
        view["surface"] = output.deck.target.info()["surface"].clone();
        view["can_show"] =
            json!(view["available"] == true && output.show_ready() && status["following"] == true);
        view["state"] = status["state"].clone();
        view["session"] = status["session"].clone();
        view["frames"] = json!(status["frames"].as_u64().unwrap_or_default());
        view["effects_busy"] = json!(status["effects_busy"] == true);
        view["playable_effects"] = json!(effects);
        view
    }
    async fn confirm_show(&self) -> Result<(), Code> {
        let mut first = None;
        loop {
            let status = self.status().await?;
            if status["state"] == "playing" {
                let session = status["session"].as_str().ok_or(STALE)?;
                let frames = status["frames"].as_u64().ok_or(STALE)?;
                if let Some((id, n)) = &first {
                    if id != session {
                        return Err(STALE);
                    }
                    if frames > *n {
                        return Ok(());
                    }
                } else {
                    first = Some((session.to_owned(), frames));
                }
            } else if first.is_some() || status["state"] == "failed" {
                return Err(STALE);
            }
            sleep(Duration::from_millis(100)).await;
        }
    }
    async fn change(&self, request: Change) -> Result<(), Code> {
        let writer = self.output.light_write.try_lock().map_err(|_| BUSY)?;
        if request.mode != Some(Mode::Off) && self.with_player(|p| p.draining()).await? {
            return Err(STALE);
        }
        if request.mode == Some(Mode::Rt)
            && (!self.output.show_ready() || self.status().await?["following"] != true)
        {
            return Err(STALE);
        }
        self.open().await?;
        let before = self.mode().await?;
        if request
            .expected_on
            .is_some_and(|on| on != (before != "off"))
        {
            return Err(STALE);
        }
        if let Some(value) = request.brightness {
            self.command(Command::Brightness(value)).await?;
        }
        if let Some([red, green, blue, white]) = request.rgbw {
            self.command(Command::Color {
                red,
                green,
                blue,
                white,
            })
            .await?;
        }
        if let Some(mode) = request.mode {
            if before != mode.name() {
                // Respect an external mode change while applying the other fields.
                if (request.rgbw.is_some() || request.brightness.is_some())
                    && self.mode().await? != before
                {
                    return Err(STALE);
                }
                self.command(Command::Mode(mode.name().to_owned())).await?;
            }
            if self.mode().await? != mode.name() {
                return Err(STALE);
            }
        }
        if let Some(expected) = request.brightness
            && self.brightness().await != Some(u64::from(expected))
        {
            return Err(Code::BAD_GATEWAY);
        }
        if request.rgbw.is_some() && self.color().await != request.rgbw {
            return Err(Code::BAD_GATEWAY);
        }
        if request.mode.is_none() && request.expected_on.is_some() && self.mode().await? != before {
            return Err(STALE);
        }
        // Waiting for playback must not block a subsequent explicit OFF.
        drop(writer);
        if request.mode == Some(Mode::Rt) {
            self.confirm_show().await?;
            if self.mode().await? != "rt" {
                return Err(STALE);
            }
        }
        Ok(())
    }
}

impl Service {
    pub(super) async fn lights(
        self: &Arc<Self>,
        grant: String,
        _: Snapshot,
    ) -> Result<Value, Code> {
        let server_id = auth::server_id(&self.state).map_err(|_| BUSY)?;
        let mut tasks = JoinSet::new();
        for output in self.snapshot() {
            if let Ok(uid) = output.light_scope(&self.state, &grant) {
                let light = Light {
                    service: self.clone(),
                    output,
                    uid,
                    grant: grant.clone(),
                };
                tasks.spawn(light.snapshot());
            }
        }
        let mut lights = Vec::new();
        while let Some(view) = tasks.join_next().await {
            lights.push(view.map_err(|_| BUSY)?);
        }
        if !auth::active(&self.state, &grant) {
            return Err(Code::UNAUTHORIZED);
        }
        lights.sort_by(|a, b| a["device_id"].as_str().cmp(&b["device_id"].as_str()));
        Ok(json!({"ok":true,"server_id":server_id,"lights":lights}))
    }
    pub(super) async fn set_light(
        self: &Arc<Self>,
        id: &str,
        grant: String,
        request: Change,
    ) -> Result<Value, Code> {
        request.validate()?;
        let output = self.output(Some(id)).ok_or(Code::FORBIDDEN)?;
        let uid = output.light_scope(&self.state, &grant)?;
        if request.device_id != uid || request.instance != output.deck.instance {
            return Err(STALE);
        }
        let light = Light {
            service: self.clone(),
            output,
            uid,
            grant,
        };
        timeout(Duration::from_secs(12), light.change(request))
            .await
            .map_err(|_| Code::GATEWAY_TIMEOUT)??;
        Ok(json!({"ok":true}))
    }
}
