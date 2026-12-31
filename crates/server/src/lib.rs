//! Runtime for a private MeowLights installation. The CLI owns the process;
//! this crate owns controller sessions, approvals and the HTTP(S) listener.
mod auth;
pub mod bonjour;
mod commands;
pub mod devices;
mod http;
mod lights;
mod managed;
mod metrics;
mod rig;
mod sessions;
mod startup;
#[cfg(test)]
mod tests;
mod xled;

use anyhow::{Context, Result};
pub use auth::{endpoint, init, invite, invite_lights, revoke};
use meowlights_protocol::{Management, Role};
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
    pub metrics: bool,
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
    tls_listener: bool,
    library: Workspace,
    shutdown: Arc<AtomicBool>,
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
    deck: Arc<Deck>,
    player: Mutex<Player>,
    light_write: tokio::sync::Mutex<()>,
}
impl Output {
    fn status(&self, role: Role) -> Value {
        let mut status = self.player.lock().unwrap().status();
        if let Some(id) = &self.id {
            status["id"] = json!(id);
            status["sync"] = json!(self.sync);
        }
        if self.deck.follow == Some(meowlights_config::Follow::Rt) {
            status["follow_rt"] = json!(true);
        }
        if role.controls()
            && let Some(program) = status["revision"]
                .as_str()
                .and_then(|r| self.deck.approved.get(r))
        {
            status["playable_effects"] = json!(program.snapshot.effect_names());
        }
        status["role"] = json!(role);
        status["instance"] = json!(self.deck.instance);
        status["live"] = json!(self.deck.device.is_some());
        status["target"] = self.deck.target.info();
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
    fn open(
        settings: Settings,
        shutdown: Arc<AtomicBool>,
        managed: Option<managed::Managed>,
    ) -> Result<Self> {
        let outputs = if managed.is_some() {
            Vec::new()
        } else {
            rig::load(&settings)?
        };
        Ok(Self {
            tls_listener: false,
            shutdown,
            outputs: outputs.into_iter().map(Arc::new).collect(),
            managed,
            library: Workspace::open(&settings.state.join("library"))?,
            fps: settings.fps,
            state: settings.state,
            limit: Arc::new(Semaphore::new(4)),
            stop_slots: Arc::new(Semaphore::new(2)),
            status_slots: Arc::new(Semaphore::new(2)),
        })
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
    fn management(&self) -> Management {
        match &self.managed {
            None => Management::Static,
            Some(manager) if manager.files.is_some() => Management::Config,
            Some(_) => Management::Devices,
        }
    }

    fn status(&self, role: Role) -> Value {
        let outputs = self.snapshot();
        let mut status = match outputs.as_slice() {
            [only] if only.id.is_none() => only.status(role),
            _ => {
                let targets: Vec<_> = outputs.iter().map(|o| o.status(role)).collect();
                json!({"ok":true,"role":role,"targets":targets})
            }
        };
        status["management"] = json!(self.management());
        if let Some(files) = self.managed.as_ref().and_then(|m| m.files.as_ref()) {
            status["config"] = files.status();
        }
        status
    }
    fn follow(&self) -> Result<()> {
        // Pre-acquire all local leases before the first worker may log in.
        let mut owners = Vec::new();
        for output in self.outputs.iter().filter(|o| o.deck.follow.is_some()) {
            let deck = &output.deck;
            let revision = deck.approved.keys().next().context("missing local show")?;
            let pin = deck.device.as_deref().context("missing device")?;
            owners.push((
                output,
                revision,
                Controller::acquire_count(pin, deck.target.leds())?,
            ));
        }
        for (output, revision, owner) in owners {
            output.player.lock().unwrap().follow(
                output.deck.clone(),
                revision.clone(),
                owner.into(),
            )?;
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
