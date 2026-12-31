//! One writer prepares immutable players off the playback path. Only an idle
//! output can be replaced; other sessions and their controller leases survive.
use super::{Deck, Output, Player, Service, auth};
use crate::devices::{self, Device, Edit, Registry};
use anyhow::{Context, Result, ensure};
use meowlights_protocol::DeviceCommand as Command;
use meowlights_studio::{Prepared, bounded, digest};
use meowlights_twinkly::{Controller, discovery::Options};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, RwLock, atomic::Ordering},
    time::Duration,
};

mod files;
mod group;
pub(super) use files::{ConfigError, Files};

#[derive(Clone)]
struct Entry {
    config: Device,
    output: Arc<Output>,
}
type Entries = BTreeMap<String, Entry>;

#[derive(Default)]
struct Desired {
    hash: String,
    entries: Entries,
}

pub(super) struct Managed {
    pub(super) files: Option<Files>,
    options: Options,
    running: RwLock<Entries>,
    desired: Mutex<Desired>,
}

impl Managed {
    pub(super) fn new(options: Options) -> Self {
        Self {
            options,
            files: None,
            running: RwLock::default(),
            desired: Mutex::default(),
        }
    }
    pub(super) fn snapshot(&self) -> Vec<Arc<Output>> {
        self.running
            .read()
            .unwrap()
            .values()
            .map(|e| e.output.clone())
            .collect()
    }
    fn prepare(&self, svc: &Service, registry: &Registry) -> Result<Entries> {
        let current = self.running.read().unwrap().clone();
        let mut next = Entries::new();
        ensure!(registry.fps == svc.fps, "set fps at server startup");
        let mut budget = devices::BUDGET;
        for (id, config) in &registry.devices {
            let entry = match current.get(id) {
                Some(e) if &e.config == config => e.clone(),
                _ => Entry::build(svc, id, config)?,
            };
            devices::charge(&mut budget, entry.bytes())?;
            next.insert(id.clone(), entry);
        }
        Ok(next)
    }
    pub(super) fn command(&self, svc: &Service, command: Command, grant: &str) -> Result<Value> {
        let mut desired = self
            .desired
            .try_lock()
            .map_err(|_| anyhow::anyhow!("device change in progress"))?;
        if matches!(&command, Command::List {}) {
            let registry = Registry::read(&svc.state)?;
            let running = self.running.read().unwrap();
            let devices: Vec<_> = registry
                .devices
                .iter()
                .map(|(id, device)| {
                    let mut item = device.describe(id);
                    item["pending"] =
                        json!(running.get(id).is_none_or(|entry| &entry.config != device));
                    item
                })
                .collect();
            return Ok(json!({"ok":true,"devices":devices}));
        }
        let mut plan = None;
        let mut result = devices::transaction(
            &svc.state,
            &self.options,
            Edit::Command(command),
            |registry, _| {
                plan = Some(self.prepare(svc, registry)?);
                ensure!(
                    !svc.shutdown.load(Ordering::Acquire) && auth::active(&svc.state, grant),
                    "inactive operator"
                );
                Ok(())
            },
        )?;
        if let Some(entries) = plan {
            *desired = Desired {
                hash: result["config_sha256"]
                    .as_str()
                    .context("missing config digest")?
                    .to_owned(),
                entries,
            };
            // Commit succeeded. A busy controller is a pending change, not a
            // failed write: never ask the caller to repeat enrollment.
            self.apply(svc, &desired.entries);
            let id = result["device"]["id"]
                .as_str()
                .context("missing device ID")?;
            let pending = self
                .running
                .read()
                .unwrap()
                .get(id)
                .is_none_or(|e| e.config != desired.entries[id].config);
            result["pending"] = json!(pending);
        }
        Ok(result)
    }
    pub(super) fn reload(&self, svc: &Service) -> Result<()> {
        let Ok(mut desired) = self.desired.try_lock() else {
            return Ok(());
        };
        if let Some(files) = &self.files {
            let result = self.reload_files(svc, files, &mut desired);
            files.failed.store(result.is_err(), Ordering::Release);
            return result;
        }
        let path = svc.state.join(devices::FILE);
        if !path.try_exists()? {
            ensure!(desired.hash.is_empty(), "missing registry");
            return Ok(());
        }
        let bytes = bounded(&path)?;
        let hash = digest(&bytes);
        if hash != desired.hash {
            let entries = self.prepare(svc, &Registry::parse(&bytes)?)?;
            *desired = Desired { hash, entries };
        }
        self.apply(svc, &desired.entries);
        Ok(())
    }
    // Busy outputs may retain older approvals during reconciliation. Budget
    // the actual active mix too, not just each complete desired installation.
    fn fits_replacements<'a>(
        &self,
        replacements: impl Iterator<Item = (&'a String, &'a Entry)> + Clone,
    ) -> bool {
        let running = self.running.read().unwrap();
        let retained = running
            .iter()
            .filter(|(id, _)| !replacements.clone().any(|(new_id, _)| new_id == *id))
            .map(|(_, entry)| entry.bytes())
            .sum::<usize>();
        retained + replacements.map(|(_, entry)| entry.bytes()).sum::<usize>() <= devices::BUDGET
    }
    fn apply(&self, svc: &Service, next: &Entries) {
        let current = self.running.read().unwrap().clone();
        let groups: std::collections::BTreeSet<_> = current
            .values()
            .chain(next.values())
            .filter_map(|e| e.output.sync.as_deref())
            .collect();
        for group in groups {
            let replacements = next
                .iter()
                .filter(|(_, entry)| entry.output.sync.as_deref() == Some(group));
            if self.fits_replacements(replacements) {
                self.apply_group(svc, group, &current, next);
            }
        }
        let mut retired = BTreeMap::new();
        for (id, old) in &current {
            if old.output.sync.is_none() && !next.contains_key(id) {
                let mut player = old.output.player.lock().unwrap();
                player.drain(true);
                // Do not retire between a mode change and its read-back.
                let Ok(_writer) = old.output.light_write.try_lock() else {
                    continue;
                };
                let mut held = None;
                if matches!(player.retire_if_idle(&mut held), Ok(true)) {
                    if let (Some(uid), Some(lease)) = (old.config.uid(), held) {
                        retired.insert(uid, lease);
                    }
                    self.running.write().unwrap().remove(id);
                }
            }
        }
        for (id, entry) in next {
            if entry.output.sync.is_some() {
                continue;
            }
            let old = current.get(id);
            if old.is_some_and(|e| Arc::ptr_eq(&e.output, &entry.output)) {
                if let Ok(mut player) = entry.output.player.try_lock() {
                    player.drain(false);
                }
                continue;
            }
            if !self.fits_replacements(std::iter::once((id, entry))) {
                continue;
            }
            // Do not admit a second name for the same controller while its
            // original name is waiting for playback to finish.
            if self
                .running
                .read()
                .unwrap()
                .iter()
                .any(|(key, e)| key != id && entry.config.conflicts(&e.config))
            {
                continue;
            }
            // Reserve a new lease before retiring a working output. For the
            // same UID the old follower hands its lease directly to the new one.
            let renamed = entry.config.uid().and_then(|uid| retired.remove(uid));
            let transfer = old.is_some_and(|o| o.can_transfer(entry));
            let deck = &entry.output.deck;
            let mut owner = None;
            if entry.output.deck.follow.is_some() && !transfer && renamed.is_none() {
                let Ok(held) = Controller::acquire_count(
                    deck.device.as_deref().expect("managed pin"),
                    deck.target.leds(),
                ) else {
                    continue;
                };
                owner = Some(held);
            }
            let mut previous = None;
            if let Some(old) = old {
                let Ok(mut player) = old.output.player.try_lock() else {
                    continue;
                };
                if !matches!(player.retire_if_idle(&mut previous), Ok(true)) {
                    continue;
                }
            }
            let mut running = self.running.write().unwrap();
            if svc.shutdown.load(Ordering::Acquire) {
                return;
            }
            let previous = renamed.or(previous.filter(|_| transfer));
            if let Err(e) = entry.activate(owner, previous) {
                eprintln!("could not activate controller for {id}: {e:#}");
                running.remove(id);
                continue;
            }
            running.insert(id.clone(), entry.clone());
        }
    }
}
impl Entry {
    fn bytes(&self) -> usize {
        self.output
            .deck
            .approved
            .values()
            .map(Prepared::bytes)
            .sum()
    }

    fn can_transfer(&self, next: &Self) -> bool {
        self.config.same_controller(&next.config)
            && self
                .output
                .player
                .try_lock()
                .is_ok_and(|player| player.holds_controller())
    }

    fn activate(
        &self,
        owner: Option<Controller>,
        previous: Option<crate::sessions::FollowLease>,
    ) -> Result<()> {
        let deck = &self.output.deck;
        if deck.follow.is_none() && previous.is_none() {
            return Ok(());
        }
        let owner = match owner {
            Some(owner) => owner.into(),
            None => {
                let mut lease = previous.context("missing owner")?;
                lease.controller = lease.controller.rebind_count(
                    deck.device.as_deref().context("missing pin")?,
                    deck.target.leds(),
                )?;
                lease
            }
        };
        if deck.follow.is_none() {
            self.output.player.lock().unwrap().adopt(owner);
            return Ok(());
        }
        let revision = deck.approved.keys().next().context("missing show")?;
        self.output
            .player
            .lock()
            .unwrap()
            .follow(deck.clone(), revision.clone(), owner)
    }
    fn build(svc: &Service, id: &str, config: &Device) -> Result<Self> {
        let target = config.target()?;
        let prepared = config.prepare(&svc.library, &target, svc.fps)?;
        let deck = Deck {
            sync: None,
            follow: config
                .following()
                .then_some(meowlights_config::Follow::Playlist),
            target,
            approved: BTreeMap::new(),
            device: Some(config.pin()?),
            instance: auth::random()?,
        };
        Self::freeze(id, config, deck, prepared, None)
    }
    fn freeze(
        id: &str,
        config: &Device,
        mut deck: Deck,
        prepared: Option<Prepared>,
        sync: Option<String>,
    ) -> Result<Self> {
        if let Some(prepared) = prepared {
            let revision = prepared.info["revision"]
                .as_str()
                .context("missing revision")?
                .to_owned();
            deck.approved.insert(revision, prepared);
        }
        let output = Arc::new(Output {
            id: Some(id.to_owned()),
            sync,
            deck: Arc::new(deck),
            player: Mutex::new(Player::default()),
            light_write: Default::default(),
        });
        Ok(Self {
            config: config.clone(),
            output,
        })
    }
}

pub(super) async fn watch(svc: Arc<Service>) {
    let mut warned = false;
    while !svc.shutdown.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let service = svc.clone();
        let update =
            tokio::task::spawn_blocking(move || service.managed.as_ref().unwrap().reload(&service))
                .await;
        let failed = !matches!(update, Ok(Ok(())));
        if failed && !warned {
            eprintln!("could not reconcile outputs; check configuration and controller leases");
        }
        warned = failed;
    }
}
