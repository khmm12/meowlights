//! Adapter for a YAML installation. Only saved enrollment records come from
//! devices.json. No generated score or assignment is persisted to server state.
use super::{Deck, Desired, Entries, Entry, Managed, Service, auth, devices};
use crate::{sessions::Timeline, xled};
use anyhow::{Context, Result, ensure};
use meowlights_config::{self as config, Installation, Tree};
use meowlights_protocol::ConfigCommand as Command;
use meowlights_studio::{bounded, digest};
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
    fn policy(&self, tree: &Tree, root: &config::Root) -> Result<()> {
        // A server-side edit cannot loosen policy, change listeners/clocks,
        // or silently introduce newly edited executable code into an auto-show.
        let changed_code =
            root.devices.values().any(|b| b.follow().is_some()) && tree.code_hash() != self.code;
        let restart = root.server != self.startup || groups(root) != self.groups || changed_code;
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
        // Only changed groups need a new shared clock. Decide for all
        // members before opening workspaces or running any effect VMs.
        let mut clocks = BTreeMap::<&str, Arc<Timeline>>::new();
        let mut planned = Vec::new();
        let mut rehearsed = BTreeSet::new();
        let lookup = |uid: &str| registry.devices.values().find(|dev| dev.uid() == Some(uid));
        let missing: BTreeSet<_> = config
            .root
            .devices
            .values()
            .filter(|b| lookup(&b.uid).is_none())
            .filter_map(|b| b.sync.as_ref())
            .collect();
        // Missing geometry blocks playback for the entire clock, not the bridges.
        let blocked_groups: BTreeSet<_> = config
            .root
            .devices
            .values()
            .filter(|b| lookup(&b.uid).is_some_and(|d| !d.has_layout()))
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
            let playable =
                saved.has_layout() && !b.sync.as_ref().is_some_and(|g| blocked_groups.contains(g));
            let track = b.playlist.as_ref().filter(|_| playable).map(|name| {
                rehearsed.insert(name.as_str());
                &config.tracks[name]
            });
            let follow = track.and_then(|_| b.follow());
            let reuse = current.get(id).filter(|old| {
                old.config == device
                    && old.output.sync == b.sync
                    && old.output.deck.follow == follow
                    && old
                        .output
                        .deck
                        .approved
                        .keys()
                        .eq(track.map(|t| &t.revision))
            });
            if reuse.is_none()
                && let Some(group) = &b.sync
            {
                clocks.entry(group).or_default();
            }
            planned.push((id, b, device, track, follow, reuse));
        }
        for (id, b, device, track, follow, reuse) in planned {
            let sync = b.sync.as_deref().and_then(|g| clocks.get(g)).cloned();
            let entry = match (reuse, sync) {
                (Some(old), None) => old.clone(),
                (_, sync) => {
                    let target = device.target()?;
                    let prepared = track
                        .map(|t| {
                            t.prepare(target.renderable()?, svc.fps, config.root.server.prefetch)
                        })
                        .transpose()
                        .with_context(|| format!("devices.{id}"))?;
                    let deck = Deck {
                        follow,
                        target,
                        device: Some(device.pin()?),
                        approved: BTreeMap::new(),
                        sync,
                        instance: auth::random()?,
                    };
                    Entry::freeze(id, &device, deck, prepared, b.sync.clone())?
                }
            };
            devices::charge(&mut remaining, entry.bytes())?;
            next.insert(id.clone(), entry);
        }
        config.smoke_test_unassigned(&rehearsed)?;
        Ok(next)
    }
    fn reconcile_files(&self, svc: &Service, files: &Files, desired: &Desired) -> Value {
        self.apply(svc, &desired.entries);
        let running = self.running.read().unwrap();
        let pending = files.listeners.lock().unwrap().reconcile(
            running
                .iter()
                .filter_map(|(id, entry)| Some((id.as_str(), entry.config.uid()?, &entry.output))),
        );
        Self::pending(&running, &desired.entries, pending)
    }

    fn pending<'a>(
        running: &'a Entries,
        desired: &'a Entries,
        mut pending: BTreeSet<&'a str>,
    ) -> Value {
        for (id, entry) in desired {
            if running
                .get(id)
                .is_none_or(|old| !Arc::ptr_eq(&old.output, &entry.output))
            {
                pending.insert(id);
            }
        }
        pending.extend(
            running
                .keys()
                .filter(|id| !desired.contains_key(*id))
                .map(String::as_str),
        );
        json!(pending)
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
        let blocked: Vec<_> = config
            .root
            .devices
            .iter()
            .filter(|(id, b)| {
                b.playlist.is_some()
                    && plan
                        .entries
                        .get(*id)
                        .is_some_and(|e| e.output.deck.approved.is_empty())
            })
            .map(|(id, _)| id)
            .collect();
        files.listeners.lock().unwrap().install(listeners);
        *desired = plan;
        let pending = self.reconcile_files(svc, files, desired);
        *files.report.write().unwrap() = json!({"revision":config.revision,"needs_enrollment":missing,"playback_blocked":blocked,"pending":pending});
    }
    pub(super) fn reload_files(
        &self,
        svc: &Service,
        files: &Files,
        desired: &mut Desired,
    ) -> Result<()> {
        let tree = Tree::read(&files.path)?;
        let root = tree.root()?;
        files.observe(&root);
        let (pins, registry) = enrollment(svc)?;
        let hash = tree.revision() + &pins;
        if hash == desired.hash {
            files.restart.store(false, Ordering::Release);
            let pending = self.reconcile_files(svc, files, desired);
            files.report.write().unwrap()["pending"] = pending;
            return Ok(());
        }
        files.policy(&tree, &root)?;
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
        if !matches!(cmd, Command::Get {}) && files.locked.load(Ordering::Acquire) {
            return Err(ConfigError::Forbidden);
        }
        let conflict = |_| ConfigError::Conflict;
        let (result, prepared) = config::transaction(
            &files.path,
            cmd,
            |root| files.observe(root),
            |tree, config| {
                files.policy(tree, &config.root)?;
                let (pins, registry) = enrollment(svc)?;
                let entries = self.build_files(svc, config, &registry)?;
                let listeners = files
                    .listeners
                    .lock()
                    .unwrap()
                    .prepare(&config.root, &files.restart)?;
                Ok((pins, registry, entries, listeners))
            },
            |(pins, ..)| {
                ensure!(
                    enrollment(svc)?.0 == *pins
                        && !files.locked.load(Ordering::Acquire)
                        && !svc.shutdown.load(Ordering::Acquire)
                        && auth::active(&svc.state, grant),
                    "inactive operator or changed enrollment"
                );
                Ok(())
            },
        )
        .map_err(conflict)?;
        if let Some((pins, registry, entries, listeners)) = prepared {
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
    let tree = Tree::read(&path)?;
    files.policy(&tree, &tree.root()?)?;
    assert_eq!(files.status()["restart_required"], false);
    write("75ms")?;
    let tree = Tree::read(&path)?;
    assert!(files.policy(&tree, &tree.root()?).is_err());
    assert_eq!(files.status()["restart_required"], true);
    Ok(())
}

#[test]
fn sync_group_reuses_every_member_before_preparation_or_replaces_all() -> Result<()> {
    use std::fs;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let mut svc = Service::open(crate::tests::settings(dir), Arc::default(), None)?;
    let managed = Managed::new(Default::default());
    let path = dir.join("meowlights.yaml");
    fs::create_dir(dir.join("effects"))?;
    fs::create_dir(dir.join("playlists"))?;
    fs::write(
        dir.join("effects/red.lua"),
        "return function() return 1,0,0,0 end",
    )?;
    for name in ["one", "two"] {
        fs::write(
            dir.join(format!("playlists/{name}.yaml")),
            "version: 1\nscenes:\n  - effect: red\n    duration: 1s\n",
        )?;
    }
    let device = |uid| {
        json!({
            "name":uid, "pin":{"uid":uid},
            "layout":{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1}]}
        })
    };
    let registry =
        serde_json::from_value(json!({"version":1,"devices":{"a":device("a"),"b":device("b")}}))?;
    let build = |svc: &Service, port| -> Result<Entries> {
        fs::write(
            &path,
            format!(
                "version: 1
server: {{fps: 12}}
devices:
  a: {{uid: a, playlist: one, sync: pair, xled: {{listen: '127.0.0.1:{port}'}}}}
  b: {{uid: b, playlist: two, sync: pair}}
"
            ),
        )?;
        let config = Installation::compile(&Tree::read(&path)?)?;
        managed.build_files(svc, &config, &registry)
    };
    let original = build(&svc, 7501)?;
    *managed.running.write().unwrap() = original.clone();
    // An invalid frame rate would fail any new track preparation.
    svc.fps = 0;
    let reused = build(&svc, 7502)?;
    svc.fps = 12;
    fs::write(
        dir.join("playlists/one.yaml"),
        "version: 1\nscenes:\n  - effect: red\n    seed: 7\n    duration: 1s\n",
    )?;
    let replaced = build(&svc, 7502)?;
    for id in ["a", "b"] {
        assert!(Arc::ptr_eq(&original[id].output, &reused[id].output));
        assert!(!Arc::ptr_eq(&original[id].output, &replaced[id].output));
    }
    assert!(Arc::ptr_eq(
        replaced["a"].output.deck.sync.as_ref().unwrap(),
        replaced["b"].output.deck.sync.as_ref().unwrap()
    ));
    // Keep both bridges but do not arm either member of a partially mapped pair.
    let mut partial = device("b");
    partial["layout"] = Value::Null;
    partial["pin"]["count"] = json!(2);
    let mixed =
        serde_json::from_value(json!({"version":1,"devices":{"a":device("a"),"b":partial}}))?;
    let config = Installation::compile(&Tree::read(&path)?)?;
    let blocked = managed.build_files(&svc, &config, &mixed)?;
    for id in ["a", "b"] {
        let deck = &blocked[id].output.deck;
        assert!(deck.approved.is_empty() && deck.follow.is_none());
    }
    Ok(())
}
