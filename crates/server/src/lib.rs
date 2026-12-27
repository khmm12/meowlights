//! Runtime for a private MeowLights installation. The CLI owns the process;
//! this crate owns controller sessions, approvals and the HTTPS listener.
mod auth;
pub mod bonjour;
pub mod devices;
mod http;
mod managed;
mod metrics;
mod rig;
mod sessions;
mod startup;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
pub use auth::{endpoint, init, invite, revoke};
use meowlights_protocol::Role;
use meowlights_studio::Workspace;
use meowlights_twinkly::Controller;
use serde_json::{Value, json};
use sessions::{Deck, Player};
pub use startup::{run, run_with_options};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Semaphore;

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
    fn status(&self, role: Role) -> Value {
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
    fn output(&self, id: Option<&str>) -> Option<Arc<Output>> {
        self.snapshot().into_iter().find(|o| o.id.as_deref() == id)
    }
    fn status(&self, role: Role) -> Value {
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
}
