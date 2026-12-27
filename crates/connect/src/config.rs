//! One source of truth for file-based installations. Path selection is local;
//! paired callers can only change a named assignment or a scene transition.
mod document;
mod playlist;
#[cfg(test)]
mod tests;
mod tree;
use crate::{private, valid_target};
use anyhow::{Context, Result, ensure};
use meowlights_studio::{Project, Render, Target, digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
};
pub(crate) use tree::Tree;

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Get {},
    Assign {
        id: String,
        playlist: String,
        if_revision: String,
    },
    SetSceneTransition {
        playlist: String,
        scene_index: usize,
        transition: Transition,
        if_revision: String,
    },
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feather: Option<f64>,
}
#[derive(Deserialize, Serialize, Default, PartialEq, Clone)]
#[serde(deny_unknown_fields, default)]
struct Metrics {
    enabled: bool,
    peer: Option<Ipv4Addr>,
}
#[derive(Deserialize, Serialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Server {
    pub listen: SocketAddrV4,
    pub read_only: bool,
    pub fps: u32,
    metrics: Metrics,
}
impl Default for Server {
    fn default() -> Self {
        Self {
            listen: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7491),
            read_only: true,
            fps: 30,
            metrics: Metrics::default(),
        }
    }
}
impl Server {
    pub fn peer(&self) -> Option<Ipv4Addr> {
        self.metrics
            .enabled
            .then(|| self.metrics.peer.unwrap_or(Ipv4Addr::LOCALHOST))
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub uid: String,
    pub playlist: Option<String>,
    #[serde(default)]
    pub follow_playlist: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Root {
    version: u32,
    #[serde(default)]
    pub server: Server,
    pub devices: BTreeMap<String, Binding>,
}
impl Root {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        let root: Self = document::parse(bytes).context("invalid installation YAML")?;
        ensure!(
            root.version == 1 && root.devices.len() <= 32,
            "expected version 1 and at most 32 devices"
        );
        private(root.server.listen)?;
        ensure!(
            (1..=60).contains(&root.server.fps),
            "server.fps must be 1..60"
        );
        if let Some(ip) = root.server.metrics.peer {
            private(SocketAddrV4::new(ip, 1))?;
        }
        let mut pins = BTreeSet::new();
        for (id, b) in &root.devices {
            ensure!(valid_target(id), "invalid device ID {id}");
            ensure!(
                !b.uid.is_empty()
                    && b.uid.len() <= 128
                    && b.uid.bytes().all(|c| c.is_ascii_graphic())
                    && pins.insert(&b.uid),
                "devices.{id}: invalid or duplicate UID"
            );
            ensure!(
                b.sync.as_deref().is_none_or(valid_target),
                "devices.{id}: invalid sync group"
            );
            ensure!(
                b.playlist.is_some() || (!b.follow_playlist && b.sync.is_none()),
                "devices.{id}: following and sync require a playlist"
            );
        }
        Ok(root)
    }
}
pub fn listen(path: &Path) -> Result<SocketAddrV4> {
    Ok(tree::root(path)?.server.listen)
}
pub(crate) struct Track {
    pub project: Project,
    pub revision: String,
    pub seconds: u64,
}
pub(crate) struct Installation {
    pub root: Root,
    pub tracks: BTreeMap<String, Track>,
    pub revision: String,
    playlists: BTreeMap<String, Value>,
    warning: Option<&'static str>,
}
impl Installation {
    #[cfg(unix)]
    fn record_sync(mut self, result: std::io::Result<()>) -> Self {
        if let Err(e) = result {
            // The rename is visible. Returning a conflict could provoke a retry.
            eprintln!("configuration replaced; directory sync failed: {e}");
            self.warning = Some("configuration saved; durability not confirmed");
        }
        self
    }
    pub(crate) fn compile(tree: &Tree) -> Result<Self> {
        let root = Root::parse(&tree.main)?;
        let mut tracks = BTreeMap::new();
        let mut playlists = BTreeMap::new();
        let mut remaining = 32usize << 20;
        for (id, source) in &tree.playlists {
            let project = playlist::compile(source, |name| Ok(tree.assets.get(name).cloned()))
                .with_context(|| format!("playlists/{id}.yaml"))?;
            let canonical = project.canonical()?;
            remaining = remaining
                .checked_sub(canonical.len())
                .context("combined projects exceed 32 MiB")?;
            let seconds = project.seconds()?;
            tracks.insert(
                id.clone(),
                Track {
                    revision: digest(&canonical),
                    project,
                    seconds,
                },
            );
            playlists.insert(id.clone(), document::parse::<Value>(source)?);
        }
        let mut groups = BTreeMap::new();
        for (id, b) in &root.devices {
            if let Some(name) = &b.playlist {
                let track = tracks
                    .get(name)
                    .with_context(|| format!("devices.{id}.playlist: unknown playlist {name}"))?;
                if let Some(group) = &b.sync {
                    let (length, count) = groups.entry(group).or_insert((track.seconds, 0));
                    ensure!(
                        *length == track.seconds,
                        "sync group {group} needs equal durations"
                    );
                    *count += 1;
                }
            }
        }
        ensure!(
            groups.values().all(|(_, n)| *n >= 2),
            "each sync group needs at least two devices"
        );
        Ok(Self {
            root,
            tracks,
            revision: tree.revision(),
            playlists,
            warning: None,
        })
    }
    pub(crate) fn describe(&self, forced: bool) -> Value {
        let mut reply = json!({"ok":true,"revision":self.revision,"server":self.root.server,"read_only":forced||self.root.server.read_only,"devices":self.root.devices,"playlists":self.playlists});
        if let Some(warning) = self.warning {
            reply["warning"] = json!(warning);
        }
        reply
    }
    pub(crate) fn rehearse(&self, assigned: &BTreeSet<&str>) -> Result<()> {
        let demo = Target::open(None)?;
        for (name, track) in &self.tracks {
            if !assigned.contains(name.as_str()) {
                track
                    .project
                    .render(&demo, self.root.server.fps, None)
                    .with_context(|| format!("playlists/{name}.yaml: simulation"))?;
            }
        }
        Ok(())
    }
}
pub fn render(path: &Path, playlist: &str, target: &Target) -> Result<Render> {
    let config = Installation::compile(&Tree::read(path)?)?;
    config
        .tracks
        .get(playlist)
        .context("unknown playlist")?
        .project
        .render(target, config.root.server.fps, None)
}
pub fn local(path: &Path, command: Command) -> Result<Value> {
    let config = tree::transaction(
        path,
        command,
        |_| {},
        |_, config| config.rehearse(&BTreeSet::new()),
        || Ok(()),
    )?;
    Ok(config.describe(false))
}
pub(crate) use tree::transaction;
