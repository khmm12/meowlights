use super::{
    auth,
    player::{Deck, Player},
    provider,
};
use anyhow::{Context, Result};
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
use meowlights_studio::{Project, Workspace, bounded};
use meowlights_twinkly::Controller;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

mod managed;
mod metrics;
mod rig;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub struct ServerOptions {
    pub config: Option<PathBuf>,
    pub read_only: bool,
    pub advertise: Option<String>,
    pub manage_devices: bool,
    pub discovery: meowlights_twinkly::discovery::Options,
}
pub struct Settings {
    pub metrics_dir: Option<PathBuf>,
    pub metrics_peer: Option<std::net::Ipv4Addr>,
    pub state: PathBuf,
    pub rig: Option<PathBuf>,
    pub map: Option<PathBuf>,
    pub device: Option<PathBuf>,
    pub allow: Vec<PathBuf>,
    pub allow_show: Vec<PathBuf>,
    pub follow_playlist: bool,
    pub fps: u32,
}
struct Service {
    shutdown: Arc<AtomicBool>,
    metrics_dir: Option<PathBuf>,
    metrics_peer: Option<std::net::Ipv4Addr>,
    fps: u32,
    state: PathBuf,
    outputs: Vec<Arc<Output>>,
    managed: Option<managed::Managed>,
    limit: Arc<Semaphore>,
    stop_slots: Arc<Semaphore>,
    status_slots: Arc<Semaphore>,
}
struct Output {
    id: Option<String>,
    sync: Option<String>,
    geometry: Vec<u8>,
    deck: Arc<Deck>,
    player: Mutex<Player>,
    follow_playlist: bool,
}
impl Output {
    fn status(&self, role: auth::Role) -> Value {
        let mut status = self.player.lock().unwrap().status();
        if let Some(id) = &self.id {
            status["id"] = json!(id);
            status["sync"] = json!(self.sync);
        }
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
}
impl Service {
    fn open(settings: Settings, shutdown: Arc<AtomicBool>) -> Result<Self> {
        let outputs = rig::load(&settings)?;
        Ok(Self {
            shutdown,
            outputs: outputs.into_iter().map(Arc::new).collect(),
            managed: None,
            metrics_dir: settings.metrics_dir,
            metrics_peer: settings.metrics_peer,
            fps: settings.fps,
            state: settings.state,
            limit: Arc::new(Semaphore::new(4)),
            stop_slots: Arc::new(Semaphore::new(2)),
            status_slots: Arc::new(Semaphore::new(2)),
        })
    }
    // All workspaces point at the same immutable revision store. Listing,
    // pulling and pushing canonical projects do not consult any geometry.
    fn library(&self) -> &Workspace {
        &self.outputs[0].deck.library
    }
    fn snapshot(&self) -> Vec<Arc<Output>> {
        match &self.managed {
            Some(manager) => manager.snapshot(),
            None => self.outputs.clone(),
        }
    }
    fn output(&self, id: Option<&str>) -> Result<Arc<Output>, Code> {
        self.snapshot()
            .into_iter()
            .find(|o| o.id.as_deref() == id)
            .ok_or(Code::NOT_FOUND)
    }
    fn status(&self, role: auth::Role) -> Value {
        let outputs = self.snapshot();
        if let [only] = outputs.as_slice()
            && only.id.is_none()
        {
            return only.status(role);
        }
        let targets: Vec<_> = outputs.iter().map(|o| o.status(role)).collect();
        let mut status = json!({"ok":true,"role":role,"targets":targets});
        if let Some(files) = self.managed.as_ref().and_then(|m| m.files.as_ref()) {
            status["config"] = files.status();
        }
        status
    }
    fn follow(&self) -> Result<()> {
        // Pre-acquire all local leases before the first worker may log in.
        let mut owners = Vec::new();
        for output in self.outputs.iter().filter(|o| o.follow_playlist) {
            let deck = &output.deck;
            let revision = deck.approved.keys().next().context("missing local show")?;
            let pin = deck.device.as_deref().context("missing device")?;
            owners.push((
                output,
                revision,
                Controller::acquire(pin, &deck.library.target.map)?,
            ));
        }
        for (output, revision, owner) in owners {
            output
                .player
                .lock()
                .unwrap()
                .follow(output.deck.clone(), revision.clone(), owner)?;
        }
        Ok(())
    }
    fn monitor(&self, closing: bool) {
        if closing {
            self.shutdown.store(true, Ordering::Release);
        }
        // A slow synchronous stop must not delay revocation on another output.
        for output in self.snapshot() {
            match output.player.try_lock() {
                Ok(mut player) => player.monitor(&self.state, closing),
                Err(std::sync::TryLockError::WouldBlock) => continue,
                Err(std::sync::TryLockError::Poisoned(err)) => {
                    err.into_inner().monitor(&self.state, true)
                }
            }
        }
    }
    fn close(&self) -> Result<()> {
        self.monitor(true);
        let mut result = Ok(());
        for output in self.snapshot() {
            // Join every owner, including after a failed release on a sibling.
            result = result.and(output.player.lock().unwrap().close());
        }
        result
    }
    fn authorize(&self, action: &str, auth: &str) -> Result<(String, auth::Role), Code> {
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
    fn dispatch(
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
            "config" => self.managed.as_ref().ok_or(Code::FORBIDDEN)?.configure(
                self,
                parse(body)?,
                &grant,
            )?,
            "devices" => self
                .managed
                .as_ref()
                .ok_or(Code::FORBIDDEN)?
                .command(self, parse(body)?, &grant)
                .map_err(conflict)?,
            "status" if target.is_none() => self.status(role),
            "status" => self.output(target)?.status(role),
            "geometry" => return Ok(self.output(target)?.geometry.clone()),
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
                let output = self.output(target)?;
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
                let output = self.output(target)?;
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

pub fn run(settings: Settings, shutdown: Arc<AtomicBool>) -> Result<Value> {
    run_with_options(settings, shutdown, ServerOptions::default())
}

pub fn run_with_options(
    mut settings: Settings,
    shutdown: Arc<AtomicBool>,
    options: ServerOptions,
) -> Result<Value> {
    anyhow::ensure!(
        !options.read_only || options.config.is_some(),
        "--read-only requires --config"
    );
    let e = auth::endpoint(&settings.state)?;
    let files = if let Some(path) = options.config {
        anyhow::ensure!(
            !options.manage_devices && settings.metrics_peer.is_none(),
            "--config controls devices and metrics"
        );
        let files = managed::Files::open(path, options.read_only)?;
        anyhow::ensure!(
            e.listen == files.startup.listen,
            "server.listen differs from pinned endpoint; initialize matching TLS state explicitly"
        );
        settings.fps = files.startup.fps;
        settings.metrics_peer = files.startup.peer();
        Some(files)
    } else {
        None
    };
    if let Some(peer) = settings.metrics_peer {
        super::private(std::net::SocketAddrV4::new(peer, 1))?;
    }
    let key = bounded(&settings.state.join("key.der"))?;
    let cert = B64.decode(e.certificate)?;
    let socket = TcpListener::bind(e.listen)?;
    let scope = &options.discovery;
    anyhow::ensure!(
        options.manage_devices
            || (scope.interface.is_none() && scope.address.is_none() && scope.fixture.is_none()),
        "discovery options require --manage-devices"
    );
    anyhow::ensure!(
        scope.fixture.is_none() || e.listen.ip().is_loopback(),
        "discovery fixture requires a loopback server"
    );
    anyhow::ensure!(
        (!options.manage_devices && files.is_none())
            || (settings.map.is_none()
                && settings.rig.is_none()
                && settings.device.is_none()
                && settings.allow.is_empty()
                && settings.allow_show.is_empty()
                && !settings.follow_playlist),
        "choose managed devices or a static rig, not both"
    );
    let mut service = Service::open(settings, shutdown.clone())?;
    if options.manage_devices || files.is_some() {
        let mut manager = managed::Managed::new(options.discovery);
        manager.files = files;
        service.managed = Some(manager);
    }
    let service = Arc::new(service);
    let _advertisement = options
        .advertise
        .as_deref()
        .map(|name| crate::bonjour::advertise(name, e.listen))
        .transpose()?;
    if let Some(manager) = &service.managed {
        if options.manage_devices {
            crate::devices::configure_fps(&service.state, service.fps)?;
        }
        manager.reload(&service)?;
    }
    service.write_metrics()?;
    let app = Router::new()
        .route("/healthz", get(|| async { Code::NO_CONTENT }))
        .route("/metrics", get(metrics::scrape))
        .route("/v1/{action}", post(request))
        .route("/v1/targets/{id}/{action}", post(request))
        .with_state(service.clone());
    provider();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async move {
            let config = RustlsConfig::from_der(vec![cert], key).await?;
            if !shutdown.load(Ordering::Acquire) {
                service.follow()?;
            }
            let handle = Handle::new();
            let mut server = from_tcp_rustls(socket, config)?.handle(handle.clone());
            server
                .http_builder()
                .http1()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10));
            if service.managed.is_some() {
                tokio::spawn(managed::watch(service.clone()));
            }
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
                        svc.monitor(closing);
                    })
                    .await;
                    if closing || result.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                shutdown.store(true, Ordering::Release);
                monitor.graceful_shutdown(Some(Duration::from_secs(2)));
            });
            let result = server
                .serve(app.into_make_service_with_connect_info::<SocketAddr>())
                .await;
            export.abort();
            service.close()?;
            result?;
            Ok(json!({"ok":true,"state":"stopped"}))
        })
}
