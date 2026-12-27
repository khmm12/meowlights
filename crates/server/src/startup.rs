//! Bind the private endpoint, start supervised workers and join them on shutdown.
use crate::{ServerOptions, Service, Settings, auth, http, managed};
use anyhow::Result;
use axum_server::{Handle, from_tcp_rustls, tls_rustls::RustlsConfig};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_protocol::check_private;
use meowlights_studio::bounded;
use serde_json::{Value, json};
use std::{
    net::{SocketAddr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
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
        check_private(std::net::SocketAddrV4::new(peer, 1))?;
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
    let app = http::router(service.clone());
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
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
