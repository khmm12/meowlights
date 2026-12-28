use super::{Route, Slot};
use axum::{
    Json,
    body::to_bytes,
    extract::{Request, State},
    http::{Method, StatusCode as Code},
};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_twinkly::bridge::{Command, Property};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, time::timeout};

const BUSY: Code = Code::SERVICE_UNAVAILABLE;
const BAD: Code = Code::BAD_REQUEST;
const TTL: u64 = 3600;

struct Session {
    verified: bool,
    expires: Instant,
}
#[derive(Default)]
pub(super) struct Sessions(BTreeMap<String, Session>);

impl Sessions {
    fn handle(&mut self, path: &str, token: &str, body: &Value) -> Result<Option<Value>, Code> {
        let now = Instant::now();
        self.0.retain(|_, s| s.expires > now);
        if path == "login" {
            let challenge = body["challenge"].as_str().ok_or(BAD)?;
            if !B64.decode(challenge).is_ok_and(|v| v.len() == 32) {
                return Err(BAD);
            }
            if self.0.values().filter(|s| !s.verified).count() >= 16 {
                return Err(BUSY);
            }
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).map_err(|_| BUSY)?;
            let key = B64.encode(bytes);
            if self.0.contains_key(&key) {
                return Err(BUSY);
            }
            self.0.insert(
                key.clone(),
                Session {
                    verified: false,
                    expires: now + Duration::from_secs(30),
                },
            );
            return Ok(Some(
                json!({"code":1000,"authentication_token":key,"authentication_token_expires_in":TTL}),
            ));
        }
        if path == "logout" {
            self.0.remove(token).ok_or(Code::UNAUTHORIZED)?;
            return Ok(Some(json!({"code":1000})));
        }
        if path == "verify" {
            let full = self.0.values().filter(|s| s.verified).count() >= 64;
            let session = self.0.get_mut(token).ok_or(Code::UNAUTHORIZED)?;
            if !session.verified {
                if full {
                    return Err(BUSY);
                }
                session.verified = true;
                session.expires = now + Duration::from_secs(TTL);
            }
            return Ok(Some(json!({"code":1000})));
        }
        if self.0.get(token).is_some_and(|s| s.verified) {
            Ok(None)
        } else {
            Err(Code::UNAUTHORIZED)
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rgbw {
    red: u8,
    green: u8,
    blue: u8,
    #[serde(default)]
    white: u8,
}

fn operation(path: &str, post: bool, body: Value) -> Result<Command, Code> {
    use Property::*;
    if !post {
        return Ok(Command::Read(match path {
            "gestalt" => Details,
            "fw/version" => Firmware,
            "led/mode" => Mode,
            "led/out/brightness" => Brightness,
            "led/color" => Color,
            "movies" => Movies,
            "movies/current" => Movie,
            _ => return Err(Code::NOT_FOUND),
        }));
    }
    Ok(match path {
        "led/mode" => {
            let mode = body["mode"].as_str().ok_or(BAD)?;
            if !matches!(
                mode,
                "color" | "demo" | "effect" | "movie" | "off" | "playlist" | "rt"
            ) {
                return Err(BAD);
            }
            Command::Mode(mode.into())
        }
        "led/out/brightness" => {
            let value = body["value"]
                .as_u64()
                .filter(|v| (1..=100).contains(v))
                .ok_or(BAD)?;
            if body["type"] != "A" {
                return Err(BAD);
            }
            Command::Brightness(value as u8)
        }
        "led/color" => {
            let Rgbw {
                red,
                green,
                blue,
                white,
            } = serde_json::from_value(body).map_err(|_| BAD)?;
            Command::Color {
                red,
                green,
                blue,
                white,
            }
        }
        "movies/current" => {
            Command::Movie(serde_json::from_value(body["id"].clone()).map_err(|_| BAD)?)
        }
        _ => return Err(Code::NOT_FOUND),
    })
}

pub(super) async fn request(State(slot): State<Slot>, req: Request) -> Result<Json<Value>, Code> {
    let route = slot.read().unwrap().clone();
    let _permit = route.limit.try_acquire().map_err(|_| BUSY)?;
    let (parts, body) = req.into_parts();
    let path = parts
        .uri
        .path()
        .strip_prefix("/xled/v1/")
        .ok_or(Code::NOT_FOUND)?;
    let post = match parts.method {
        Method::GET => false,
        Method::POST => true,
        _ => return Err(Code::METHOD_NOT_ALLOWED),
    };
    let token = parts
        .headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let body = if post {
        let data = timeout(Duration::from_secs(2), to_bytes(body, 2048))
            .await
            .map_err(|_| Code::REQUEST_TIMEOUT)?
            .map_err(|_| Code::PAYLOAD_TOO_LARGE)?;
        let value: Value = serde_json::from_slice(&data).map_err(|_| BAD)?;
        if !value.is_object() {
            return Err(BAD);
        }
        value
    } else {
        Value::Null
    };
    if !route.current.load(Ordering::Acquire) {
        return Err(BUSY);
    }
    if !post && matches!(path, "login" | "verify" | "logout") {
        return Err(Code::METHOD_NOT_ALLOWED);
    }
    if (post || path != "gestalt")
        && let Some(local) = route.sessions.lock().unwrap().handle(path, token, &body)?
    {
        return Ok(Json(local));
    }
    let command = operation(path, post, body)?;
    let mut result = timeout(Duration::from_secs(7), dispatch(&route, command))
        .await
        .map_err(|_| Code::GATEWAY_TIMEOUT)??;
    if post {
        return Ok(Json(json!({"code":1000})));
    }
    // Only expose fields used by the stock client, even on public gestalt.
    let fields: &[&str] = match path {
        "gestalt" => &[
            "uuid",
            "mac",
            "device_name",
            "product_code",
            "led_profile",
            "number_of_led",
            "bytes_per_led",
        ],
        "fw/version" => &["version"],
        "led/mode" => &["mode"],
        "led/out/brightness" => &["value", "mode", "type"],
        "led/color" => &["red", "green", "blue", "white"],
        "movies" => &["movies"],
        "movies/current" => &["id"],
        _ => return Err(Code::NOT_FOUND),
    };
    result
        .as_object_mut()
        .ok_or(Code::BAD_GATEWAY)?
        .retain(|key, _| fields.contains(&key.as_str()));
    result["code"] = json!(1000);
    Ok(Json(result))
}

async fn dispatch(route: &Arc<Route>, mut command: Command) -> Result<Value, Code> {
    let output = route.output.read().unwrap().upgrade().ok_or(BUSY)?;
    // HA refreshes immediately after selecting RT. Allow reads to wait for
    // preflight and first-frame acknowledgement, leaving 2 s for device I/O.
    // Don't let a delayed write override a later user choice.
    let deadline = Instant::now()
        + match command {
            Command::Read(_) => Duration::from_secs(5),
            _ => Duration::from_millis(750),
        };
    loop {
        if !route.current.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(BUSY);
        }
        let (tx, rx) = oneshot::channel();
        let current = route.clone();
        let unsubmitted = if let Ok(mut player) = output.player.try_lock() {
            if let Some(owner) = player.idle_controller() {
                if let Ok(mut controller) = owner.try_lock_owned() {
                    let totals = player.totals.clone();
                    tokio::task::spawn_blocking(move || {
                        if tx.is_closed() || !current.current.load(Ordering::Acquire) {
                            return;
                        }
                        let result = controller
                            .connect_counted(&totals.reauthentications)
                            .execute(command);
                        drop(controller);
                        let _ = tx.send(result);
                    });
                    None
                } else {
                    Some(command)
                }
            } else {
                player.bridge.submit(
                    command,
                    tx,
                    move |tx| !tx.is_closed() && current.current.load(Ordering::Acquire),
                    |tx, result| {
                        let _ = tx.send(result);
                    },
                )
            }
        } else {
            Some(command)
        };
        let Some(pending) = unsubmitted else {
            return rx.await.map_err(|_| BUSY)?.map_err(|_| Code::BAD_GATEWAY);
        };
        command = pending;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
