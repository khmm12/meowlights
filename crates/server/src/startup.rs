//! Bind the private endpoint, start supervised workers and join them on shutdown.
use crate::{ServerOptions, Service, Settings, auth, http, managed};
use anyhow::Result;
use axum_server::{
    Handle,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use meowlights_studio::bounded;
use serde_json::{Value, json};
use std::{
    net::TcpListener,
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
    let id = auth::identity(&settings.state)?;
    let e = id.endpoint;
    let mut listen = id.bind.unwrap_or(e.address);
    let files = if let Some(path) = options.config {
        anyhow::ensure!(
            !options.manage_devices && !settings.metrics,
            "--config controls devices and metrics"
        );
        let files = managed::Files::open(path, options.read_only)?;
        listen = files.startup.listen;
        settings.fps = files.startup.fps;
        settings.metrics = files.startup.metrics;
        Some(files)
    } else {
        None
    };
    let metrics = settings.metrics;
    let socket = TcpListener::bind(listen)?;
    let scheme = e.scheme();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let tls = if let Some(pin) = e.certificate {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let key = bounded(&settings.state.join("key.der"))?;
        Some(runtime.block_on(RustlsConfig::from_der(vec![B64.decode(pin)?], key))?)
    } else {
        None
    };
    let scope = &options.discovery;
    anyhow::ensure!(
        options.manage_devices
            || (scope.interface.is_none() && scope.address.is_none() && scope.fixture.is_none()),
        "discovery options require --manage-devices"
    );
    anyhow::ensure!(
        scope.fixture.is_none() || listen.ip().is_loopback(),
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
    let managed = if options.manage_devices || files.is_some() {
        let mut manager = managed::Managed::new(options.discovery);
        manager.files = files;
        Some(manager)
    } else {
        None
    };
    let mut service = Service::open(settings, shutdown.clone(), managed)?;
    service.tls_listener = tls.is_some();
    let service = Arc::new(service);
    let _advertisement = options
        .advertise
        .as_deref()
        .map(|name| crate::bonjour::advertise(name, e.address, scheme))
        .transpose()?;
    if let Some(manager) = &service.managed {
        if options.manage_devices {
            crate::devices::configure_fps(&service.state, service.fps)?;
        }
        let _entered = runtime.enter();
        manager.reload(&service)?;
    }
    let app = http::router(service.clone(), metrics).into_make_service();
    runtime.block_on(async move {
        if !shutdown.load(Ordering::Acquire) {
            service.follow()?;
        }
        let handle = Handle::new();
        let mut server = axum_server::from_tcp(socket)?.handle(handle.clone());
        server
            .http_builder()
            .http1()
            .timer(hyper_util::rt::TokioTimer::new())
            .header_read_timeout(Duration::from_secs(10));
        if service.managed.is_some() {
            tokio::spawn(managed::watch(service.clone()));
        }
        let monitor = handle.clone();
        let watcher = service.clone();
        tokio::spawn(async move {
            if let Some(addr) = monitor.listening().await {
                eprintln!("listening {scheme}://{addr}");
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
        let result = match tls {
            Some(config) => {
                server
                    .acceptor(RustlsAcceptor::new(config))
                    .serve(app)
                    .await
            }
            None => server.serve(app).await,
        };
        service.close()?;
        result?;
        Ok(json!({"ok":true,"state":"stopped"}))
    })
}
