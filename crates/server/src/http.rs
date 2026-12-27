//! HTTPS routes, authorization and request dispatch.
use crate::{Service, auth, managed::ConfigError};
use anyhow::Result;
use axum::{
    Router,
    body::to_bytes,
    extract::{ConnectInfo, Path as Route, Request, State},
    http::{StatusCode as Code, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use meowlights_protocol::{Play, Pull, Role, Stop, check_private};
use meowlights_studio::Project;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

pub(super) fn router(service: Arc<Service>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { Code::NO_CONTENT }))
        .route("/metrics", get(scrape))
        .route("/v1/{action}", post(request))
        .route("/v1/targets/{id}/{action}", post(request))
        .with_state(service)
}

impl Service {
    fn authorize(&self, action: &str, auth: &str) -> Result<(String, Role), Code> {
        let (id, role) = auth::authorize(&self.state, auth).map_err(|_| Code::UNAUTHORIZED)?;
        match action {
            "devices"
                if !role.controls()
                    || !self.managed.as_ref().is_some_and(|m| m.files.is_none()) =>
            {
                Err(Code::FORBIDDEN)
            }
            "config"
                if !role.controls()
                    || self
                        .managed
                        .as_ref()
                        .and_then(|m| m.files.as_ref())
                        .is_none() =>
            {
                Err(Code::FORBIDDEN)
            }
            "push" if !role.writes() => Err(Code::FORBIDDEN),
            "play" | "stop" if !role.controls() => Err(Code::FORBIDDEN),
            _ => Ok((id, role)),
        }
    }
    pub(super) fn dispatch(
        &self,
        target: Option<&str>,
        action: &str,
        auth: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Code> {
        let denied = |_| Code::UNAUTHORIZED;
        let invalid = |_| Code::BAD_REQUEST;
        let conflict = |_| Code::CONFLICT;
        if target.is_some() && !matches!(action, "status" | "geometry" | "play" | "stop") {
            return Err(Code::NOT_FOUND);
        }
        if action == "pair" {
            return encode(auth::redeem(&self.state, auth).map_err(denied)?);
        }
        let (grant, role) = self.authorize(action, auth)?;
        let library = self.library();
        let reply = match action {
            "config" => self
                .managed
                .as_ref()
                .ok_or(Code::FORBIDDEN)?
                .configure(self, parse(body)?, &grant)
                .map_err(|error| match error {
                    ConfigError::Forbidden => Code::FORBIDDEN,
                    ConfigError::Conflict => Code::CONFLICT,
                })?,
            "devices" => self
                .managed
                .as_ref()
                .ok_or(Code::FORBIDDEN)?
                .command(self, parse(body)?, &grant)
                .map_err(conflict)?,
            "status" if target.is_none() => self.status(role),
            "status" => self.output(target).ok_or(Code::NOT_FOUND)?.status(role),
            "geometry" => return Ok(self.output(target).ok_or(Code::NOT_FOUND)?.geometry.clone()),
            "list" => json!({"ok":true,"revisions":library.revisions().map_err(invalid)?}),
            "pull" => {
                let Pull { revision } = parse(body)?;
                return library
                    .load(&revision)
                    .and_then(|p| p.canonical())
                    .map_err(invalid);
            }
            "push" => {
                let p = Project::parse(body).map_err(invalid)?;
                let info = library.store(&p).map_err(invalid)?;
                json!({"ok":true,"revision":info["revision"]})
            }
            "play" => {
                let Play { revision, instance } = parse(body)?;
                let output = self.output(target).ok_or(Code::NOT_FOUND)?;
                let mut player = output.player.lock().unwrap();
                // This request may have waited behind stop while the closing
                // monitor skipped this mutex. Never admit a new session then.
                if self.shutdown.load(Ordering::Acquire) {
                    return Err(Code::CONFLICT);
                }
                player
                    .start(output.deck.clone(), revision, &instance, grant)
                    .map_err(conflict)?
            }
            "stop" => {
                let Stop { session } = parse(body)?;
                let output = self.output(target).ok_or(Code::NOT_FOUND)?;
                output
                    .player
                    .lock()
                    .unwrap()
                    .stop(&session)
                    .map_err(conflict)?
            }
            _ => return Err(Code::NOT_FOUND),
        };
        encode(reply)
    }
}
pub(super) fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Code> {
    serde_json::from_slice(bytes).map_err(|_| Code::BAD_REQUEST)
}
fn encode(v: Value) -> Result<Vec<u8>, Code> {
    serde_json::to_vec(&v).map_err(|_| Code::INTERNAL_SERVER_ERROR)
}
#[derive(Deserialize)]
struct RouteParams {
    id: Option<String>,
    action: String,
}
async fn request(
    State(s): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Route(RouteParams { id, action }): Route<RouteParams>,
    req: Request,
) -> Result<Response, Code> {
    let SocketAddr::V4(addr) = peer else {
        return Err(Code::FORBIDDEN);
    };
    check_private(addr).map_err(|_| Code::FORBIDDEN)?;
    let auth = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|s| s.to_str().ok())
        .filter(|s| s.len() <= 140)
        .ok_or(Code::UNAUTHORIZED)?
        .to_owned();
    // Authenticate before accepting a slow body and check again at dispatch
    // in case the profile was revoked while the upload was in flight.
    if action != "pair" {
        let (svc, op, header) = (s.clone(), action.clone(), auth.clone());
        tokio::task::spawn_blocking(move || svc.authorize(&op, &header))
            .await
            .map_err(|_| Code::INTERNAL_SERVER_ERROR)??;
    }
    let slots = match action.as_str() {
        "stop" => &s.stop_slots,
        "status" => &s.status_slots,
        _ => &s.limit,
    };
    let permit = slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let (limit, seconds) = if action == "push" {
        (8 << 20, 12)
    } else {
        (2048, 2)
    };
    let body = tokio::time::timeout(
        Duration::from_secs(seconds),
        to_bytes(req.into_body(), limit),
    )
    .await
    .map_err(|_| Code::REQUEST_TIMEOUT)?
    .map_err(|_| Code::PAYLOAD_TOO_LARGE)?;
    let bytes = tokio::task::spawn_blocking(move || {
        let _guard = permit;
        s.dispatch(id.as_deref(), &action, &auth, &body)
    })
    .await
    .map_err(|_| Code::INTERNAL_SERVER_ERROR)??;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

async fn scrape(
    State(s): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Response, Code> {
    let Some(allowed) = s.metrics_peer else {
        return Err(Code::NOT_FOUND);
    };
    if peer.ip() != allowed {
        return Err(Code::FORBIDDEN);
    }
    let permit = s
        .limit
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let text = tokio::task::spawn_blocking(move || {
        let _guard = permit;
        s.metrics()
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(Code::SERVICE_UNAVAILABLE)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response())
}
