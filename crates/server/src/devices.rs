//! Desired devices, distinct from the runtime and from the portable project library.
//! All writers share this transaction. The wire format cannot name a local path,
//! choose a network address, supply a pin, or change the server's discovery scope.
use crate::auth;
use anyhow::{Context, Result, ensure};
use meowlights_core::Layout;
use meowlights_protocol::{DeviceCommand as Command, valid_digest, valid_target};
use meowlights_studio::{Prefetch, Prepared, Snapshot, Target, Workspace, bounded, digest};
use meowlights_twinkly::{
    Controller,
    discovery::{self, Options},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Device {
    name: String,
    pin: Value,
    layout: Value,
    assignment: Option<Assignment>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Assignment {
    source: Source,
    follow_playlist: bool,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Source {
    Project(String),
    // Only selected by a trusted local user. Never accepted on the wire.
    Show { path: PathBuf, revision: String },
}
impl Device {
    pub(crate) fn uid(&self) -> Option<&str> {
        self.pin["uid"].as_str()
    }
    /// A YAML installation borrows only calibration and identity, never an old assignment.
    pub(crate) fn enrollment(&self) -> Self {
        let mut saved = self.clone();
        saved.assignment = None;
        saved
    }
    pub(crate) fn same_controller(&self, other: &Self) -> bool {
        self.pin["uid"] == other.pin["uid"]
    }
    pub(crate) fn conflicts(&self, other: &Self) -> bool {
        self.same_controller(other) || self.pin["ip"] == other.pin["ip"]
    }
    pub(crate) fn geometry(&self) -> Result<Vec<u8>> {
        Layout::geometry_only(&serde_json::to_vec(&self.layout)?)
    }
    pub(crate) fn pin(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.pin)?)
    }
    pub(crate) fn following(&self) -> bool {
        self.assignment.as_ref().is_some_and(|a| a.follow_playlist)
    }
    pub(crate) fn prepare(&self, library: &Workspace, fps: u32) -> Result<Option<Prepared>> {
        let Some(a) = &self.assignment else {
            return Ok(None);
        };
        let prefetch = Prefetch::default();
        let prepared = match &a.source {
            Source::Project(hash) => library
                .load(hash)?
                .prepare(&library.target, fps, prefetch)?,
            Source::Show { path, revision } => {
                let snapshot = Snapshot::load(path)?;
                ensure!(
                    snapshot.fingerprint() == *revision,
                    "local score changed; assign the reviewed version again"
                );
                library
                    .target
                    .prepare_local_snapshot(snapshot, fps, prefetch)?
            }
        };
        Ok(Some(prepared))
    }
    pub(crate) fn describe(&self, id: &str) -> Value {
        let revision = self.assignment.as_ref().and_then(|a| match &a.source {
            Source::Project(hash) => Some(hash),
            _ => None,
        });
        json!({"id":id,"name":self.name,"uid":self.pin["uid"],"code":self.pin["code"],"count":self.pin["count"],"ip":self.pin["ip"],"assigned":self.assignment.is_some(),"revision":revision,"follow_playlist":self.following()})
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registry {
    version: u32,
    #[serde(default = "default_fps")]
    pub(crate) fps: u32,
    pub(crate) devices: BTreeMap<String, Device>,
}
fn default_fps() -> u32 {
    30
}
pub(crate) const BUDGET: usize = 128 << 20;
pub(crate) fn charge(remaining: &mut usize, bytes: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes)
        .context("managed show limit: 128 MiB of assets and frame buffers")?;
    Ok(())
}
pub(crate) const FILE: &str = "devices.json";
impl Registry {
    pub(crate) fn read(state: &Path) -> Result<Self> {
        let path = state.join(FILE);
        if !path.try_exists()? {
            return Ok(Self {
                version: 1,
                fps: default_fps(),
                devices: BTreeMap::new(),
            });
        }
        Self::parse(&bounded(&path)?)
    }
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let result: Self = serde_json::from_slice(bytes)?;
        result.validate()?;
        Ok(result)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1 && self.devices.len() <= 32 && (1..=60).contains(&self.fps),
            "invalid managed device registry"
        );
        let mut pins = Vec::new();
        for (id, dev) in &self.devices {
            ensure!(valid_target(id), "invalid device ID");
            let map = Target::from_capture(&dev.geometry()?, false)?;
            pins.push((dev.pin()?, map.map.leds()));
        }
        Controller::validate_set(pins.iter().map(|(pin, n)| (pin.as_slice(), *n)))
    }
    fn validate_shows(&self, state: &Path) -> Result<()> {
        let mut budget = BUDGET;
        for d in self.devices.values() {
            let w = Workspace::open(
                &state.join("library"),
                Target::from_capture(&d.geometry()?, false)?,
            )?;
            if let Some(prepared) = d.prepare(&w, self.fps)? {
                charge(&mut budget, prepared.bytes())?;
            }
        }
        Ok(())
    }
    fn persist(&self, state: &Path) -> Result<String> {
        let bytes = serde_json::to_vec_pretty(self)?;
        ensure!(bytes.len() <= 8 << 20, "device registry exceeds 8 MiB");
        let mut file = NamedTempFile::new_in(state)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(state.join(FILE))?;
        #[cfg(unix)]
        File::open(state)?.sync_all()?;
        Ok(digest(&bytes))
    }
    fn device(&mut self, id: &str) -> Result<&mut Device> {
        self.devices.get_mut(id).context("unknown managed device")
    }
    fn change(&mut self, options: &Options, action: Edit) -> Result<String> {
        match action {
            Edit::LocalShow {
                id,
                show,
                follow_playlist,
            } => {
                let device = self.device(&id)?;
                let path = show.canonicalize()?;
                // The transaction's validation reads and checks this exact
                // revision against the enrolled layout before persisting it.
                let revision = Snapshot::load(&path)?.fingerprint();
                device.assignment = Some(Assignment {
                    source: Source::Show { path, revision },
                    follow_playlist,
                });
                Ok(id)
            }
            Edit::Command(Command::Assign {
                id,
                revision,
                follow_playlist,
            }) => {
                ensure!(
                    valid_digest(&revision),
                    "expected a published project revision"
                );
                self.device(&id)?.assignment = Some(Assignment {
                    source: Source::Project(revision),
                    follow_playlist,
                });
                Ok(id)
            }
            Edit::Command(Command::Add { selector, id }) => {
                ensure!(
                    valid_target(&id) && !self.devices.contains_key(&id) && self.devices.len() < 32,
                    "invalid or already used device ID, or device limit reached"
                );
                let items = discovery::discover(options)?;
                let c = discovery::select(&items, &selector)?;
                ensure!(
                    !self
                        .devices
                        .values()
                        .any(|d| d.pin["uid"] == c.uid || d.pin["ip"] == c.ip.to_string()),
                    "controller already registered; use refresh for a changed address"
                );
                let (pin, map) = discovery::capture(c, options)?;
                self.devices.insert(
                    id.clone(),
                    Device {
                        name: c.name.clone(),
                        pin: serde_json::from_slice(&pin)?,
                        layout: serde_json::from_slice(&Layout::geometry_only(&map)?)?,
                        assignment: None,
                    },
                );
                Ok(id)
            }
            Edit::Command(Command::Refresh { id }) => {
                let device = self.device(&id)?;
                let uid = device.pin["uid"].as_str().context("missing device UID")?;
                let items = discovery::discover(options)?;
                let mut matching = items.iter().filter(|item| item.uid == uid);
                let c = matching.next().context("registered device not found")?;
                ensure!(
                    matching.next().is_none()
                        && device.pin["code"] == c.code
                        && device.pin["count"] == c.count,
                    "ambiguous or incompatible device"
                );
                // Only change the address. Retain the original firmware, fallback
                // and ordered layout checks in preflight, even after DHCP churn.
                device.pin["ip"] = json!(c.ip);
                device.name = c.name.clone();
                Ok(id)
            }
            _ => anyhow::bail!("expected a device change"),
        }
    }
}

pub(crate) enum Edit {
    Command(Command),
    LocalShow {
        id: String,
        show: PathBuf,
        follow_playlist: bool,
    },
}

pub(crate) fn transaction(
    state: &Path,
    options: &Options,
    edit: Edit,
    check: impl FnOnce(&Registry, &str) -> Result<()>,
) -> Result<Value> {
    match edit {
        Edit::Command(Command::Discover {}) => {
            return Ok(json!({"ok":true,"devices":discovery::discover(options)?}));
        }
        Edit::Command(Command::List {}) => {
            let r = Registry::read(state)?;
            return Ok(
                json!({"ok":true,"devices":r.devices.iter().map(|(k,v)|v.describe(k)).collect::<Vec<_>>()}),
            );
        }
        _ => {}
    }
    auth::endpoint(state).context("initialize the private server state first")?;
    let _writer = writer(state)?;
    let mut registry = Registry::read(state)?;
    let id = registry.change(options, edit)?;
    registry.validate()?;
    check(&registry, &id)?;
    let version = registry.persist(state)?;
    Ok(json!({"ok":true,"device":registry.devices[&id].describe(&id),"config_sha256":version}))
}

fn writer(state: &Path) -> Result<File> {
    let guard = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(state.join(".devices.lock"))?;
    guard
        .try_lock()
        .context("another device change is in progress")?;
    Ok(guard)
}

// Local edits must use the same render rate and memory limit as the daemon.
pub(crate) fn configure_fps(state: &Path, fps: u32) -> Result<()> {
    let _writer = writer(state)?;
    let mut registry = Registry::read(state)?;
    if registry.fps != fps {
        registry.fps = fps;
        registry.validate()?;
        registry.validate_shows(state)?;
        registry.persist(state)?;
    }
    Ok(())
}
fn local_edit(state: &Path, options: &Options, edit: Edit) -> Result<Value> {
    transaction(state, options, edit, |r, _| r.validate_shows(state))
}
pub fn local(state: &Path, options: &Options, command: Command) -> Result<Value> {
    local_edit(state, options, Edit::Command(command))
}
pub fn assign_show(state: &Path, id: &str, show: &Path, follow_playlist: bool) -> Result<Value> {
    local_edit(
        state,
        &Options::default(),
        Edit::LocalShow {
            id: id.to_owned(),
            show: show.to_owned(),
            follow_playlist,
        },
    )
}

#[test]
fn managed_budget_is_shared_across_assignments() {
    let mut remaining = BUDGET;
    charge(&mut remaining, BUDGET - 10).unwrap();
    assert!(charge(&mut remaining, 11).is_err());
    charge(&mut remaining, 10).unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn managed_validation_accepts_long_local_shows_but_rejects_source_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("show.json");
    let effect = tmp.path().join("show.lua");
    std::fs::write(&path, br#"{"scenes":[{"file":"show.lua","seconds":3600}]}"#)?;
    std::fs::write(&effect, "return function() return 1,2,3,4 end")?;
    let layout = serde_json::from_slice(meowlights_studio::DEMO)?;
    let mut registry = Registry {
        version: 1,
        fps: 30,
        devices: BTreeMap::from([(
            "fir".to_owned(),
            Device {
                name: "fir".to_owned(),
                pin: Value::Null,
                layout,
                assignment: None,
            },
        )]),
    };
    registry.change(
        &Options::default(),
        Edit::LocalShow {
            id: "fir".to_owned(),
            show: path,
            follow_playlist: false,
        },
    )?;
    registry.validate_shows(tmp.path())?;
    std::fs::write(&effect, "return function() return 4,3,2,1 end")?;
    let changed = registry.validate_shows(tmp.path());
    assert!(matches!(changed, Err(e) if e.to_string().contains("local score changed")));
    Ok(())
}
