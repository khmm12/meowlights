//! Adapter for a YAML installation. Only saved enrollment records come from
//! devices.json. No generated score or assignment is persisted to server state.
use super::{Deck, Desired, Entries, Entry, Managed, Service, Workspace, auth, devices};
use crate::{sessions::Timeline, xled};
use anyhow::{Context, Result, ensure};
use meowlights_config::{self as config, Installation, Tree};
use meowlights_protocol::ConfigCommand as Command;
use meowlights_studio::{Target, bounded, digest};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

type Groups = BTreeMap<String, String>;
fn groups(root: &config::Root) -> Groups {
    root.devices
        .iter()
        .filter_map(|(id, b)| Some((id.clone(), b.sync.clone()?)))
        .collect()
}
pub(crate) struct Files {
    path: PathBuf,
    pub(crate) startup: config::Server,
    groups: Groups,
    code: String,
    locked: AtomicBool,
    restart: AtomicBool,
    pub(super) failed: AtomicBool,
    report: RwLock<Value>,
    listeners: Mutex<xled::Listeners>,
}
impl Files {
    pub(crate) fn open(path: PathBuf, forced: bool) -> Result<Self> {
        let tree = Tree::read(&path)?;
        let root = tree.root()?;
        Ok(Self {
            path,
            groups: groups(&root),
            code: tree.code_hash(),
            locked: AtomicBool::new(forced || root.server.read_only),
            startup: root.server,
            restart: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            report: RwLock::new(Value::Null),
            listeners: Mutex::default(),
        })
    }
    pub(crate) fn status(&self) -> Value {
        let mut summary = self.report.read().unwrap().clone();
        summary["read_only"] = json!(self.locked.load(Ordering::Acquire));
        summary["restart_required"] = json!(self.restart.load(Ordering::Acquire));
        summary["reload_failed"] = json!(self.failed.load(Ordering::Acquire));
        summary
    }
    fn observe(&self, root: &config::Root) {
        if root.server.read_only {
            self.locked.store(true, Ordering::Release);
        }
    }
    fn policy(&self, tree: &Tree) -> Result<()> {
        let root = tree.root()?;
        self.observe(&root);
        // A server-side edit cannot loosen policy, change listeners/clocks,
        // or silently introduce newly edited executable code into an auto-show.
        let changed_code =
            root.devices.values().any(|b| b.follow().is_some()) && tree.code_hash() != self.code;
        let restart = root.server != self.startup || groups(&root) != self.groups || changed_code;
        self.restart.store(restart, Ordering::Release);
        ensure!(
            !restart,
            "server settings, sync membership or automatic show code changed; review and restart"
        );
        Ok(())
    }
}

fn enrollment(svc: &Service) -> Result<(String, devices::Registry)> {
    let path = svc.state.join(devices::FILE);
    if !path.try_exists()? {
        return Ok((String::new(), devices::Registry::read(&svc.state)?));
    }
    let data = bounded(&path)?;
    Ok((digest(&data), devices::Registry::parse(&data)?))
}
pub(crate) enum ConfigError {
    Forbidden,
    Conflict,
}

impl Managed {
    fn build_files(
        &self,
        svc: &Service,
        config: &Installation,
        registry: &devices::Registry,
    ) -> Result<Entries> {
        let current = self.running.read().unwrap().clone();
        // A pin moving between two existing names cannot be acquired before
        // the other name retires. Do not retry a circular handoff forever.
        for (id, binding) in &config.root.devices {
            if current.iter().any(|(old_id, old)| {
                old_id != id
                    && config.root.devices.contains_key(old_id)
                    && old.config.uid() == Some(&binding.uid)
            }) {
                self.files
                    .as_ref()
                    .expect("file installation")
                    .restart
                    .store(true, Ordering::Release);
                anyhow::bail!("moving a controller between existing outputs requires restart");
            }
        }
        let mut next = Entries::new();
        let mut remaining = devices::BUDGET;
        let mut clocks = BTreeMap::<String, Arc<Timeline>>::new();
        let mut rehearsed = BTreeSet::new();
        let lookup = |uid: &str| registry.devices.values().find(|dev| dev.uid() == Some(uid));
        let missing: BTreeSet<_> = config
            .root
            .devices
            .values()
            .filter(|b| lookup(&b.uid).is_none())
            .filter_map(|b| b.sync.as_ref())
            .collect();
        for (id, b) in &config.root.devices {
            let Some(saved) = lookup(&b.uid) else {
                continue;
            };
            if b.sync.as_ref().is_some_and(|group| missing.contains(group)) {
                continue;
            }
            let device = saved.enrollment();
            let track = b.playlist.as_ref().map(|name| {
                rehearsed.insert(name.as_str());
                &config.tracks[name]
            });
            let entry = match current.get(id) {
                Some(old)
                    if b.sync.is_none()
                        && old.config == device
                        && old.output.deck.follow == b.follow()
                        && old.output.deck.approved.keys().next() == track.map(|t| &t.revision) =>
                {
                    old.clone()
                }
                _ => {
                    let geometry = device.geometry()?;
                    let target = Target::from_capture(&geometry, false)?;
                    let library = Workspace::open(&svc.state.join("library"), target)?;
                    let prepared = track
                        .map(|t| t.prepare(&library.target, svc.fps, config.root.server.prefetch))
                        .transpose()
                        .with_context(|| format!("devices.{id}"))?;
                    let sync = b
                        .sync
                        .as_ref()
                        .map(|g| clocks.entry(g.clone()).or_default().clone());
                    let deck = Deck {
                        follow: b.follow(),
                        library,
                        device: Some(device.pin()?),
                        approved: BTreeMap::new(),
                        sync,
                        instance: auth::random()?,
                    };
                    Entry::freeze(id, &device, geometry, deck, prepared, b.sync.clone())?
                }
            };
            devices::charge(&mut remaining, entry.bytes())?;
            next.insert(id.clone(), entry);
        }
        // A member's clock and its output must be reused or replaced together.
        for group in clocks.keys() {
            let members: Vec<_> = next
                .iter()
                .filter(|(_, e)| e.output.sync.as_ref() == Some(group))
                .map(|(k, _)| k.clone())
                .collect();
            if members.iter().all(|id| {
                current.get(id).is_some_and(|old| {
                    let a = &next[id];
                    old.config == a.config
                        && old.output.deck.follow == a.output.deck.follow
                        && old
                            .output
                            .deck
                            .approved
                            .keys()
                            .eq(a.output.deck.approved.keys())
                })
            }) {
                for id in members {
                    next.insert(id.clone(), current[&id].clone());
                }
            }
        }
        config.smoke_test_unassigned(&rehearsed)?;
        Ok(next)
    }
    fn report_files(&self, files: &Files, desired: &Desired) {
        let running = self.running.read().unwrap();
        let mut pending = BTreeSet::new();
        let listeners = files.listeners.lock().unwrap();
        let mut ready = BTreeMap::new();
        for (id, entry) in running.iter() {
            let Some(uid) = entry.config.uid() else {
                continue;
            };
            let enabled = listeners.enabled(uid);
            if let Ok(mut player) = entry.output.player.try_lock()
                && player.enable_bridge(&entry.output.deck, enabled).is_err()
            {
                pending.insert(id);
                continue;
            }
            if enabled {
                ready.insert(uid, &entry.output);
            }
        }
        listeners.attach(&ready);
        for (id, e) in &desired.entries {
            if running
                .get(id)
                .is_none_or(|o| !Arc::ptr_eq(&o.output, &e.output))
            {
                pending.insert(id);
            }
        }
        pending.extend(
            running
                .keys()
                .filter(|id| !desired.entries.contains_key(*id)),
        );
        let mut summary = files.report.write().unwrap();
        summary["pending"] = json!(pending);
    }
    fn install(
        &self,
        svc: &Service,
        files: &Files,
        desired: &mut Desired,
        config: &Installation,
        registry: &devices::Registry,
        (plan, listeners): (Desired, xled::Plan),
    ) {
        let missing: Vec<_> = config
            .root
            .devices
            .iter()
            .filter(|(_, b)| {
                !registry
                    .devices
                    .values()
                    .any(|d| d.uid() == Some(b.uid.as_str()))
            })
            .map(|(id, _)| id)
            .collect();
        files.listeners.lock().unwrap().install(listeners);
        *desired = plan;
        *files.report.write().unwrap() =
            json!({"revision":config.revision,"needs_enrollment":missing,"pending":[]});
        self.apply(svc, &desired.entries);
        self.report_files(files, desired);
    }
    pub(super) fn reload_files(
        &self,
        svc: &Service,
        files: &Files,
        desired: &mut Desired,
    ) -> Result<()> {
        let tree = Tree::read(&files.path)?;
        let (pins, registry) = enrollment(svc)?;
        let hash = tree.revision() + &pins;
        if hash == desired.hash {
            files.restart.store(false, Ordering::Release);
            self.apply(svc, &desired.entries);
            self.report_files(files, desired);
            return Ok(());
        }
        files.policy(&tree)?;
        let config = Installation::compile(&tree)?;
        let entries = self.build_files(svc, &config, &registry)?;
        let listeners = files
            .listeners
            .lock()
            .unwrap()
            .prepare(&config.root, &files.restart)?;
        ensure!(
            Tree::read(&files.path)?.revision() == config.revision && enrollment(svc)?.0 == pins,
            "configuration changed during preparation"
        );
        self.install(
            svc,
            files,
            desired,
            &config,
            &registry,
            (Desired { hash, entries }, listeners),
        );
        Ok(())
    }
    pub(crate) fn configure(
        &self,
        svc: &Service,
        cmd: Command,
        grant: &str,
    ) -> Result<Value, ConfigError> {
        let files = self.files.as_ref().ok_or(ConfigError::Forbidden)?;
        let mut desired = self.desired.try_lock().map_err(|_| ConfigError::Conflict)?;
        let write = !matches!(cmd, Command::Get {});
        if write && files.locked.load(Ordering::Acquire) {
            return Err(ConfigError::Forbidden);
        }
        let conflict = |_| ConfigError::Conflict;
        let (pins, registry) = enrollment(svc).map_err(conflict)?;
        let mut entries = None;
        let result = config::transaction(
            &files.path,
            cmd,
            |root| files.observe(root),
            |tree, config| {
                if write {
                    files.policy(tree)?;
                    entries = Some((
                        self.build_files(svc, config, &registry)?,
                        files
                            .listeners
                            .lock()
                            .unwrap()
                            .prepare(&config.root, &files.restart)?,
                    ));
                }
                Ok(())
            },
            || {
                ensure!(
                    enrollment(svc)?.0 == pins
                        && !files.locked.load(Ordering::Acquire)
                        && !svc.shutdown.load(Ordering::Acquire)
                        && auth::active(&svc.state, grant),
                    "inactive operator or changed enrollment"
                );
                Ok(())
            },
        )
        .map_err(conflict)?;
        if let Some((entries, listeners)) = entries {
            let hash = result.revision.clone() + &pins;
            self.install(
                svc,
                files,
                &mut desired,
                &result,
                &registry,
                (Desired { hash, entries }, listeners),
            );
            files.failed.store(false, Ordering::Release);
        }
        let mut reply = result.describe(files.locked.load(Ordering::Acquire));
        reply["runtime"] = files.status();
        Ok(reply)
    }
}

#[test]
fn prefetch_changes_require_restart_but_equivalent_durations_do_not() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("meowlights.yaml");
    let write = |prefetch: &str| {
        std::fs::write(
            &path,
            format!("version: 1\nserver: {{prefetch: {prefetch}}}\ndevices: {{}}\n"),
        )
    };
    write("2s")?;
    let files = Files::open(path.clone(), false)?;
    write("2000ms")?;
    files.policy(&Tree::read(&path)?)?;
    assert_eq!(files.status()["restart_required"], false);
    write("75ms")?;
    assert!(files.policy(&Tree::read(&path)?).is_err());
    assert_eq!(files.status()["restart_required"], true);
    Ok(())
}
