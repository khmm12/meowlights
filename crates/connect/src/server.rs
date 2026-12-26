use super::{
    auth,
    player::{Deck, Player},
    provider,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::to_bytes,
    extract::{ConnectInfo, Path as Route, Request, State},
    http::{StatusCode as Code, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use axum_server::{Handle, from_tcp_rustls, tls_rustls::RustlsConfig};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_core::Layout;
use meowlights_studio::{DEMO, Project, Target, Workspace, bounded};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

mod metrics;
#[cfg(test)]
mod tests;

pub struct Settings {
    pub metrics_dir: Option<PathBuf>,
    pub metrics_peer: Option<std::net::Ipv4Addr>,
    pub state: PathBuf,
    pub map: Option<PathBuf>,
    pub device: Option<PathBuf>,
    pub allow: Vec<PathBuf>,
    pub allow_show: Vec<PathBuf>,
    pub follow_playlist: bool,
    pub fps: u32,
}
struct Service {
    metrics_dir: Option<PathBuf>,
    metrics_peer: Option<std::net::Ipv4Addr>,
    fps: u32,
    state: PathBuf,
    geometry: Vec<u8>,
    deck: Arc<Deck>,
    player: Mutex<Player>,
    limit: Arc<Semaphore>,
    stop_slots: Arc<Semaphore>,
    status_slots: Arc<Semaphore>,
}
impl Service {
    fn open(settings: Settings) -> Result<Self> {
        let Settings {
            metrics_dir,
            metrics_peer,
            state,
            map,
            device,
            allow,
            allow_show,
            follow_playlist,
            fps,
        } = settings;
        ensure!(
            !follow_playlist || (device.is_some() && allow.is_empty() && allow_show.len() == 1),
            "--follow-playlist requires a device, exactly one --allow-show and no --allow"
        );
        let count = allow.len() + allow_show.len();
        ensure!(count <= 32, "approved show limit: 32 cycles / 128 MiB");
        let bytes = match map {
            Some(p) => bounded(&p)?,
            None => DEMO.to_vec(),
        };
        let geometry = Layout::geometry_only(&bytes)?;
        let simulated = bytes == DEMO;
        ensure!(
            device.is_none() || (!simulated && count > 0),
            "device requires a saved map and at least one approved show"
        );
        let target = Target::from_capture(&geometry, simulated)?;
        let library = Workspace::open(&state.join("library"), target)?;
        let mut approved = BTreeMap::new();
        let mut budget = 128 << 20;
        // File paths come exclusively from the local command line. In particular,
        // never retry a malformed portable project as a filesystem score.
        let projects = allow
            .iter()
            .map(|file| Project::parse(&bounded(file)?)?.render(&library.target, fps, None));
        let shows = allow_show
            .iter()
            .map(|file| library.target.local_show(file, fps));
        for render in projects.chain(shows) {
            let render = render?;
            ensure!(
                render.data.len() <= budget,
                "approved show limit: 32 cycles / 128 MiB"
            );
            budget -= render.data.len();
            // Approval is not publication. Only an explicit push stores source.
            let revision = render.info["revision"]
                .as_str()
                .context("missing revision")?;
            approved.insert(revision.to_owned(), render);
        }
        let device = device.as_deref().map(bounded).transpose()?;
        let deck = Arc::new(Deck {
            library,
            approved,
            device,
            instance: auth::random()?,
        });
        Ok(Self {
            metrics_dir,
            metrics_peer,
            fps,
            state,
            geometry,
            deck,
            player: Mutex::new(Player::default()),
            limit: Arc::new(Semaphore::new(4)),
            stop_slots: Arc::new(Semaphore::new(2)),
            status_slots: Arc::new(Semaphore::new(2)),
        })
    }
    fn status(&self, role: auth::Role) -> Value {
        let mut status = self.player.lock().unwrap().status();
        status["role"] = json!(role);
        status["instance"] = json!(self.deck.instance);
        status["live"] = json!(self.deck.device.is_some());
        status["target"] = self.deck.library.target.info.clone();
        status["approved"] = json!(
            self.deck
                .approved
                .values()
                .map(|r| &r.info)
                .collect::<Vec<_>>()
        );
        status
    }
    fn authorize(&self, action: &str, auth: &str) -> Result<(String, auth::Role), Code> {
        let (id, role) = auth::authorize(&self.state, auth).map_err(|_| Code::UNAUTHORIZED)?;
        match action {
            "push" if !role.writes() => Err(Code::FORBIDDEN),
            "play" | "stop" if !role.controls() => Err(Code::FORBIDDEN),
            _ => Ok((id, role)),
        }
    }
    fn dispatch(&self, action: &str, auth: &str, body: &[u8]) -> Result<Vec<u8>, Code> {
        let denied = |_| Code::UNAUTHORIZED;
        let invalid = |_| Code::BAD_REQUEST;
        let conflict = |_| Code::CONFLICT;
        if action == "pair" {
            return encode(auth::redeem(&self.state, auth).map_err(denied)?);
        }
        let (grant, role) = self.authorize(action, auth)?;
        let library = &self.deck.library;
        let reply = match action {
            "status" => self.status(role),
            "geometry" => return Ok(self.geometry.clone()),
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
                self.player
                    .lock()
                    .unwrap()
                    .start(self.deck.clone(), revision, &instance, grant)
                    .map_err(conflict)?
            }
            "stop" => {
                let Stop { session } = parse(body)?;
                self.player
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pull {
    revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Play {
    revision: String,
    instance: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stop {
    session: String,
}
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Code> {
    serde_json::from_slice(bytes).map_err(|_| Code::BAD_REQUEST)
}
fn encode(v: Value) -> Result<Vec<u8>, Code> {
    serde_json::to_vec(&v).map_err(|_| Code::INTERNAL_SERVER_ERROR)
}
async fn request(
    State(s): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Route(action): Route<String>,
    req: Request,
) -> Result<Response, Code> {
    let SocketAddr::V4(addr) = peer else {
        return Err(Code::FORBIDDEN);
    };
    super::private(addr).map_err(|_| Code::FORBIDDEN)?;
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
        s.dispatch(&action, &auth, &body)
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

pub fn run(settings: Settings, shutdown: Arc<AtomicBool>) -> Result<Value> {
    if let Some(peer) = settings.metrics_peer {
        super::private(std::net::SocketAddrV4::new(peer, 1))?;
    }
    let e = auth::endpoint(&settings.state)?;
    let key = bounded(&settings.state.join("key.der"))?;
    let cert = B64.decode(e.certificate)?;
    let socket = TcpListener::bind(e.listen)?;
    let follow = settings.follow_playlist;
    let service = Arc::new(Service::open(settings)?);
    service.write_metrics()?;
    let app = Router::new()
        .route("/healthz", get(|| async { Code::NO_CONTENT }))
        .route("/metrics", get(metrics::scrape))
        .route("/v1/{action}", post(request))
        .with_state(service.clone());
    provider();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async move {
            let config = RustlsConfig::from_der(vec![cert], key).await?;
            if follow && !shutdown.load(Ordering::Acquire) {
                let deck = &service.deck;
                let revision = deck.approved.keys().next().context("missing local show")?;
                service
                    .player
                    .lock()
                    .unwrap()
                    .follow(deck.clone(), revision.clone())?;
            }
            let handle = Handle::new();
            let mut server = from_tcp_rustls(socket, config)?.handle(handle.clone());
            server
                .http_builder()
                .http1()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10));
            let exporter = service.clone();
            let export = tokio::spawn(async move {
                if exporter.metrics_dir.is_none() {
                    return;
                }
                loop {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    let svc = exporter.clone();
                    if !matches!(
                        tokio::task::spawn_blocking(move || svc.write_metrics()).await,
                        Ok(Ok(()))
                    ) {
                        eprintln!("could not refresh metrics textfile");
                    }
                }
            });
            let monitor = handle.clone();
            let watcher = service.clone();
            tokio::spawn(async move {
                if let Some(addr) = monitor.listening().await {
                    eprintln!("listening https://{addr}");
                }
                loop {
                    let closing = shutdown.load(Ordering::Acquire);
                    let svc = watcher.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        svc.player.lock().unwrap().monitor(&svc.state, closing);
                    })
                    .await;
                    if closing || result.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                monitor.graceful_shutdown(Some(Duration::from_secs(2)));
            });
            let result = server
                .serve(app.into_make_service_with_connect_info::<SocketAddr>())
                .await;
            export.abort();
            service.player.lock().unwrap().close()?;
            result?;
            Ok(json!({"ok":true,"state":"stopped"}))
        })
}
