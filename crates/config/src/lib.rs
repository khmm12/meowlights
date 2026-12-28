//! One source of truth for file-based installations. Path selection is local;
//! paired callers can only change a named assignment or a scene transition.
mod document;
mod playlist;
#[cfg(test)]
mod tests;
mod tree;
use anyhow::{Context, Result, ensure};
use meowlights_protocol::{ConfigCommand as Command, check_bind, valid_target};
use meowlights_studio::{Prefetch, Prepared, Project, Render, Snapshot, Target};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
};
pub use tree::Tree;

#[derive(Deserialize, Serialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct Server {
    pub listen: SocketAddrV4,
    pub read_only: bool,
    pub fps: u32,
    pub metrics: bool,
    #[serde(serialize_with = "write_prefetch", deserialize_with = "read_prefetch")]
    pub prefetch: Prefetch,
}
fn read_prefetch<'de, D: Deserializer<'de>>(d: D) -> Result<Prefetch, D::Error> {
    let value = String::deserialize(d)?;
    playlist::integer_duration_ms(&value)
        .and_then(|ms| Prefetch::from_millis(ms).ok())
        .ok_or_else(|| D::Error::custom("server.prefetch: expected integer ms or s, 50ms..10s"))
}
fn write_prefetch<S: Serializer>(prefetch: &Prefetch, s: S) -> Result<S::Ok, S::Error> {
    let ms = prefetch.millis();
    if ms.is_multiple_of(1000) {
        s.collect_str(&format_args!("{}s", ms / 1000))
    } else {
        s.collect_str(&format_args!("{ms}ms"))
    }
}
impl Default for Server {
    fn default() -> Self {
        Self {
            listen: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7491),
            read_only: true,
            fps: 30,
            metrics: false,
            prefetch: Prefetch::default(),
        }
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Xled {
    pub listen: SocketAddrV4,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xled: Option<Xled>,
    pub uid: String,
    pub playlist: Option<String>,
    #[serde(default)]
    pub follow_playlist: bool,
    #[serde(default)]
    pub follow_rt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    Playlist,
    Rt,
}
impl Binding {
    pub fn follow(&self) -> Option<Follow> {
        if self.follow_rt {
            Some(Follow::Rt)
        } else {
            self.follow_playlist.then_some(Follow::Playlist)
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    version: u32,
    #[serde(default)]
    pub server: Server,
    pub devices: BTreeMap<String, Binding>,
}
pub fn overlaps(a: SocketAddrV4, b: SocketAddrV4) -> bool {
    a.port() == b.port() && (a.ip() == b.ip() || a.ip().is_unspecified() || b.ip().is_unspecified())
}

impl Root {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let root: Self = document::parse(bytes).context("invalid installation YAML")?;
        ensure!(
            root.version == 1 && root.devices.len() <= 32,
            "expected version 1 and at most 32 devices"
        );
        check_bind(root.server.listen)?;
        ensure!(
            (1..=60).contains(&root.server.fps),
            "server.fps must be 1..60"
        );
        let mut pins = BTreeSet::new();
        let mut listeners = vec![root.server.listen];
        for (id, b) in &root.devices {
            if let Some(xled) = &b.xled {
                let addr = xled.listen;
                check_bind(addr).with_context(|| format!("devices.{id}.xled.listen"))?;
                ensure!(
                    !listeners.iter().any(|other| overlaps(*other, addr)),
                    "devices.{id}.xled.listen conflicts with another listener"
                );
                listeners.push(addr);
            }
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
                !(b.follow_playlist && b.follow_rt),
                "devices.{id}: choose either follow_playlist or follow_rt"
            );
            ensure!(
                b.playlist.is_some() || (b.follow().is_none() && b.sync.is_none()),
                "devices.{id}: following and sync require a playlist"
            );
        }
        Ok(root)
    }
}
pub fn listen(path: &Path) -> Result<SocketAddrV4> {
    Ok(tree::root(path)?.server.listen)
}
enum Program {
    Portable(Project),
    Local { snapshot: Snapshot, target: Target },
}
pub struct Track {
    program: Program,
    size: usize,
    pub revision: String,
    seconds: u64,
}
impl Track {
    pub fn render(&self, target: &Target, fps: u32) -> Result<Render> {
        match &self.program {
            Program::Portable(p) => p.render(target, fps, None),
            Program::Local { snapshot, .. } => target.local_snapshot(snapshot, fps),
        }
    }
    pub fn prepare(&self, target: &Target, fps: u32, prefetch: Prefetch) -> Result<Prepared> {
        match &self.program {
            Program::Portable(p) => p.prepare(target, fps, prefetch),
            Program::Local { snapshot, .. } => {
                target.prepare_local_snapshot(snapshot.clone(), fps, prefetch)
            }
        }
    }
    fn rehearsal_target<'a>(&'a self, demo: &'a Target) -> &'a Target {
        match &self.program {
            Program::Portable(_) => demo,
            Program::Local { target, .. } => target,
        }
    }
}
pub struct Installation {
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
    pub fn compile(tree: &Tree) -> Result<Self> {
        let root = tree.root()?;
        let mut tracks = BTreeMap::new();
        let mut playlists = BTreeMap::new();
        let mut remaining = 32usize << 20;
        for (id, source) in &tree.playlists {
            let track = playlist::compile(source, |name| Ok(tree.assets.get(name).cloned()))
                .with_context(|| format!("playlists/{id}.yaml"))?;
            remaining = remaining
                .checked_sub(track.size)
                .context("combined projects exceed 32 MiB")?;
            tracks.insert(id.clone(), track);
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
    pub fn describe(&self, forced: bool) -> Value {
        let mut reply = json!({"ok":true,"revision":self.revision,"server":self.root.server,"read_only":forced||self.root.server.read_only,"devices":self.root.devices,"playlists":self.playlists});
        if let Some(warning) = self.warning {
            reply["warning"] = json!(warning);
        }
        reply
    }
    fn validate_unassigned(
        &self,
        assigned: &BTreeSet<&str>,
        validate: impl Fn(&Track, &Target) -> Result<()>,
    ) -> Result<()> {
        let demo = Target::open(None)?;
        for (name, track) in &self.tracks {
            if !assigned.contains(name.as_str()) {
                validate(track, track.rehearsal_target(&demo))
                    .with_context(|| format!("playlists/{name}.yaml: simulation"))?;
            }
        }
        Ok(())
    }
    pub fn smoke_test_unassigned(&self, assigned: &BTreeSet<&str>) -> Result<()> {
        self.validate_unassigned(assigned, |track, target| {
            track.prepare(target, self.root.server.fps, self.root.server.prefetch)?;
            Ok(())
        })
    }
    fn rehearse(&self) -> Result<()> {
        self.validate_unassigned(&BTreeSet::new(), |track, target| {
            track.render(target, self.root.server.fps)?;
            Ok(())
        })
    }
}
pub fn render(path: &Path, playlist: &str, target: &Target) -> Result<Render> {
    let config = Installation::compile(&Tree::read(path)?)?;
    config
        .tracks
        .get(playlist)
        .context("unknown playlist")?
        .render(target, config.root.server.fps)
}
/// Run a complete offline rehearsal, including effect and recording validation.
pub fn check(path: &Path) -> Result<Value> {
    let config = Installation::compile(&Tree::read(path)?)?;
    config.rehearse()?;
    Ok(config.describe(false))
}
pub fn local(path: &Path, command: Command) -> Result<Value> {
    let (config, _) = tree::transaction(
        path,
        command,
        |_| {},
        |_, config| config.rehearse(),
        |_| Ok(()),
    )?;
    Ok(config.describe(false))
}
pub use tree::transaction;
