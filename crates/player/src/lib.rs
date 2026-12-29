//! Render a seekable offline cycle or sample a bounded streaming cursor.
mod audition;
mod cursor;
#[cfg(test)]
mod cursor_tests;
mod playback;
mod recording;
#[cfg(test)]
mod recording_tests;
mod transition;
#[cfg(test)]
mod transition_tests;
use anyhow::{Context, Result, ensure};
pub use cursor::{Cursor, StreamingCursor};
use meowlights_core::{Layout, Renderer};
pub use playback::{FrozenCycle, Stats, play, play_frozen, play_frozen_observed};
pub use playback::{play_clock, slot_at};
use recording::Recording;
pub use recording::layout_fingerprint;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
pub use transition::TransitionAsset;
use transition::{Blend, Transition};

/// A literal effect seed, or one derived per session or playlist iteration.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Seed {
    Session,
    Iteration,
    #[serde(untagged)]
    Fixed(u32),
}

// Derived enum decoding also accepts maps such as {"session": null}.
// Only scalar seeds are valid in either YAML or JSON.
impl<'de> Deserialize<'de> for Seed {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged, expecting = "a u32, session or iteration")]
        enum Scalar {
            Number(u32),
            Text(String),
        }
        match Scalar::deserialize(d)? {
            Scalar::Number(n) => Ok(Self::Fixed(n)),
            Scalar::Text(s) => match s.as_str() {
                "session" => Ok(Self::Session),
                "iteration" => Ok(Self::Iteration),
                _ => Err(serde::de::Error::custom(
                    "expected a u32, session or iteration",
                )),
            },
        }
    }
}

impl Default for Seed {
    fn default() -> Self {
        Self::Fixed(0)
    }
}

impl Seed {
    fn resolve(self, root: u32, scene: usize, cycle: u64) -> u32 {
        if let Self::Fixed(value) = self {
            return value;
        }
        // Fixed-width inputs keep the mapping stable across platforms and seeks.
        let mut hash = Sha256::new();
        hash.update(root.to_le_bytes());
        hash.update((scene as u32).to_le_bytes());
        if matches!(self, Self::Iteration) {
            hash.update(cycle.to_le_bytes());
        }
        u32::from_le_bytes(hash.finalize()[..4].try_into().unwrap())
    }
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Score {
    #[serde(default)]
    fade_ms: u32,
    scenes: Vec<Scene>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Scene {
    file: PathBuf,
    seconds: u32,
    #[serde(default)]
    seed: Seed,
    #[serde(skip_serializing_if = "Option::is_none")]
    fade_ms: Option<u32>,
    transition: Option<Transition>,
}

impl Score {
    pub fn seconds(&self) -> u64 {
        self.scenes.iter().map(|s| u64::from(s.seconds)).sum()
    }
    fn check_project_names(&self) -> Result<()> {
        let transitions: std::collections::BTreeSet<_> = self
            .scenes
            .iter()
            .filter_map(|s| s.transition.as_ref().map(|t| t.file.as_path()))
            .collect();
        for scene in &self.scenes {
            let check = |p: &Path, transition: bool| -> Result<()> {
                let key = p.to_str().context("invalid name")?;
                ensure!(
                    !key.contains(['/', '\\'])
                        && if transition {
                            TransitionAsset::of(p).is_some()
                        } else {
                            // Only .mask.wasm was reserved in portable v1 projects.
                            !key.ends_with(".mask.wasm") && !transitions.contains(p)
                        },
                    "expected a flat effect name or a .mask.lua, .mask.wasm, .shader.lua or .shader.wasm transition: {key}"
                );
                Ok(())
            };
            check(&scene.file, false)?;
            if let Some(t) = &scene.transition {
                check(&t.file, true)?;
            }
        }
        Ok(())
    }
}

// Keep the trusted file format separate from the canonical Score schema used
// for portable projects and MCP. A portable score is a strict subset.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileScore {
    #[serde(default)]
    fade_ms: u32,
    scenes: Vec<FileScene>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileScene {
    file: PathBuf,
    seconds: u32,
    #[serde(default)]
    seed: Seed,
    fade_ms: Option<u32>,
    transition: Option<Transition>,
    fps: Option<u32>,
    layout: Option<String>,
}
impl FileScene {
    fn fade_ms(&self, default: u32) -> u32 {
        self.fade_ms.unwrap_or(default)
    }

    fn check_source(&self) -> Result<()> {
        if self.file.extension().is_some_and(|ext| ext == "wrgb") {
            ensure!(
                matches!(self.seed, Seed::Fixed(_)),
                "dynamic seeds require a procedural effect"
            );
            ensure!(
                matches!(self.fps, Some(1..=240))
                    && self.layout.as_ref().is_some_and(|s| !s.is_empty()),
                "WRGB recording needs 1..240 fps and a layout fingerprint"
            );
        } else {
            ensure!(
                self.fps.is_none() && self.layout.is_none(),
                "fps/layout only apply to WRGB recordings"
            );
        }
        Ok(())
    }
}

enum Source<'a> {
    Effect(Renderer<'a>, u32),
    Recording(Recording<'a>),
}
impl Source<'_> {
    fn sample(&mut self, ns: u64) -> Result<&[u8]> {
        match self {
            Self::Effect(effect, seed) => effect.sample(ns / 1000, *seed),
            Self::Recording(recording) => Ok(recording.sample(ns)),
        }
    }
}

/// The exact bytes hashed are the bytes compiled, even if a file is replaced.
/// Clones share that immutable data.
#[derive(Clone)]
pub struct Snapshot {
    data: Arc<ResolvedScore>,
    id: [u8; 32],
}
struct ResolvedScore {
    score: FileScore,
    assets: BTreeMap<PathBuf, Box<[u8]>>,
    scene_ends: Vec<u64>,
}
fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        path.is_file(),
        "expected a regular file: {}",
        path.display()
    );
    let mut bytes = Vec::new();
    File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "score or asset budget exceeded");
    Ok(bytes)
}
impl Snapshot {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = read(path, 256 * 1024)?;
        let base = path.parent().context("missing score directory")?;
        Self::resolve(&raw, |name, limit| read(&base.join(name), limit))
    }
    /// Portable projects supply all bytes in memory. Never fall back to disk.
    pub fn from_assets(score: &Score, assets: &BTreeMap<String, Vec<u8>>) -> Result<Self> {
        score.check_project_names()?;
        Self::from_local_assets(&serde_json::to_vec(score)?, assets)
    }
    pub fn fingerprint(&self) -> String {
        format!("{:x}", sha2::digest::Output::<Sha256>::from(self.id))
    }
    /// A locally compiled score may also reference recorded frames. No disk fallback.
    pub fn from_local_assets(raw: &[u8], assets: &BTreeMap<String, Vec<u8>>) -> Result<Self> {
        Self::resolve(raw, |name, limit| {
            let key = name.to_str().context("invalid asset name")?;
            let asset = assets
                .get(key)
                .with_context(|| format!("missing asset: {key}"))?;
            ensure!(asset.len() <= limit, "asset budget exceeded");
            Ok(asset.clone())
        })
    }
    fn resolve(raw: &[u8], load: impl Fn(&Path, usize) -> Result<Vec<u8>>) -> Result<Self> {
        ensure!(raw.len() <= 256 * 1024, "score budget exceeded");
        let mut hash = Sha256::new();
        let score: FileScore = serde_json::from_slice(raw).context("invalid score")?;
        hash.update((raw.len() as u64).to_le_bytes());
        hash.update(raw);
        ensure!(
            (1..=128).contains(&score.scenes.len()),
            "expected 1..128 scenes"
        );
        let mut assets = BTreeMap::new();
        let mut budget = 32 << 20;
        for (i, scene) in score.scenes.iter().enumerate() {
            scene.check_source()?;
            let fade = scene.fade_ms(score.fade_ms);
            ensure!(
                (1..=3600).contains(&scene.seconds) && fade <= scene.seconds * 1000,
                "scenes[{i}]: invalid scene length or fade"
            );
            if let Some(t) = &scene.transition {
                ensure!(
                    fade > 0 && score.scenes.len() > 1,
                    "scenes[{i}].transition needs a positive fade and at least two scenes"
                );
                t.check()
                    .with_context(|| format!("scenes[{i}].transition"))?;
            }
            for name in std::iter::once(&scene.file).chain(scene.transition.iter().map(|t| &t.file))
            {
                ensure!(name.is_relative(), "expected a score-relative path");
                if !assets.contains_key(name) {
                    let bytes = load(name, budget.min(8 << 20))?;
                    budget -= bytes.len();
                    hash.update((bytes.len() as u64).to_le_bytes());
                    hash.update(&bytes);
                    assets.insert(name.clone(), bytes.into_boxed_slice());
                }
            }
        }
        let scene_ends = score
            .scenes
            .iter()
            .scan(0, |end, scene| {
                *end += u64::from(scene.seconds);
                Some(*end)
            })
            .collect();
        Ok(Self {
            data: Arc::new(ResolvedScore {
                score,
                assets,
                scene_ends,
            }),
            id: hash.finalize().into(),
        })
    }

    pub fn seconds(&self) -> u64 {
        *self.data.scene_ends.last().unwrap()
    }

    pub fn asset_bytes(&self) -> usize {
        self.data.assets.values().map(|bytes| bytes.len()).sum()
    }

    pub fn scene_count(&self) -> usize {
        self.data.score.scenes.len()
    }

    fn open_source<'a>(
        &'a self,
        map: &'a Layout,
        i: usize,
        layout: &mut Option<String>,
        recording_checked: bool,
        root: u32,
        cycle: u64,
    ) -> Result<Source<'a>> {
        let s = &self.data.score.scenes[i];
        let bytes = &self.data.assets[&s.file];
        match (s.fps, &s.layout) {
            (Some(rate), Some(expected)) => {
                ensure!(
                    layout.get_or_insert_with(|| layout_fingerprint(map)) == expected,
                    "recording requires its exact layout: {}",
                    s.file.display()
                );
                let check = if recording_checked {
                    Ok(())
                } else {
                    Recording::validate(map, bytes)
                };
                check.map(|()| Source::Recording(Recording::from_validated(map, bytes, rate)))
            }
            _ => Renderer::from_asset(map, &s.file, bytes)
                .map(|(r, _)| Source::Effect(r, s.seed.resolve(root, i, cycle))),
        }
        .with_context(|| format!("load {}", s.file.display()))
    }

    fn fade_ns(&self, i: usize) -> u64 {
        if self.scene_count() == 1 {
            return 0;
        }
        let score = &self.data.score;
        u64::from(score.scenes[i].fade_ms(score.fade_ms)) * 1_000_000
    }

    fn previous_scene(&self, i: usize) -> usize {
        if i == 0 {
            self.scene_count() - 1
        } else {
            i - 1
        }
    }

    fn open_fade<'a>(&self, map: &'a Layout, i: usize, outgoing: Source<'a>) -> Result<Fade<'a>> {
        let scenes = &self.data.score.scenes;
        let prev = &scenes[self.previous_scene(i)];
        let blend = match &scenes[i].transition {
            Some(t) => t.open(map, &self.data.assets[&t.file])?,
            None => Blend::Crossfade,
        };
        Ok(Fade {
            outgoing,
            blend,
            scene: i,
            duration_ns: self.fade_ns(i),
            tail_ns: u64::from(prev.seconds) * 1_000_000_000,
        })
    }

    pub fn compile(&self, map: &Layout, fps: u32) -> Result<Cycle> {
        self.render(map, fps, || false)
    }
    pub fn render(&self, map: &Layout, fps: u32, cancel: impl Fn() -> bool) -> Result<Cycle> {
        check_format(map, fps)?;
        let scenes = &self.data.score.scenes;
        let seconds = self.seconds();
        let stride = map.leds() * 4;
        let bytes = seconds * u64::from(fps) * stride as u64;
        ensure!(
            seconds <= 3600 && bytes <= 64 << 20,
            "cycle exceeds 1 hour or 64 MiB"
        );
        let mut data = Vec::with_capacity(bytes as usize);
        let mut layout = None;
        // Keep the outgoing source alive through its tail. Mix last -> first after
        // rendering the last dwell, so state is never reconstructed by seeking.
        let blend = |i: usize, old: Source<'_>, frames: &mut [u8]| -> Result<()> {
            let fade_ns = self.fade_ns(i);
            if fade_ns == 0 {
                return Ok(());
            }
            ensure!(!cancel(), "render cancelled");
            let mut fade = self.open_fade(map, i, old)?;
            for (k, frame) in frames.chunks_exact_mut(stride).enumerate() {
                let ns = frame_ns(k as u64, fps);
                if ns >= fade_ns {
                    break;
                }
                ensure!(!cancel(), "render cancelled");
                fade.apply(k as u64, ns, frame)?;
            }
            Ok(())
        };
        let mut previous = None;
        for (i, s) in scenes.iter().enumerate() {
            ensure!(!cancel(), "render cancelled");
            let mut next = self.open_source(map, i, &mut layout, false, 0, 0)?;
            let start = data.len();
            for k in 0..s.seconds * fps {
                ensure!(!cancel(), "render cancelled");
                let ns = frame_ns(u64::from(k), fps);
                data.extend_from_slice(next.sample(ns)?);
            }
            if let Some(old) = previous.replace(next) {
                blend(i, old, &mut data[start..])?;
            }
        }
        if let Some(last) = previous {
            blend(0, last, &mut data)?;
        }
        ensure!(!cancel(), "render cancelled");
        Ok(Cycle {
            data,
            stride,
            fps,
            id: self.id,
        })
    }
}
fn check_format(map: &Layout, fps: u32) -> Result<()> {
    ensure!(
        (1..=60).contains(&fps) && map.leds() <= 4096,
        "expected 1..60 fps and at most 4096 LEDs"
    );
    Ok(())
}

fn frame_ns(slot: u64, fps: u32) -> u64 {
    slot * 1_000_000_000 / u64::from(fps)
}

struct Fade<'a> {
    outgoing: Source<'a>,
    blend: Blend<'a>,
    scene: usize,
    duration_ns: u64,
    tail_ns: u64,
}

impl Fade<'_> {
    fn apply(&mut self, slot: u64, ns: u64, frame: &mut [u8]) -> Result<()> {
        let outgoing = self.outgoing.sample(self.tail_ns + ns)?;
        self.blend
            .apply(ns as f64 / self.duration_ns as f64, outgoing, frame)
            .with_context(|| format!("scenes[{}].transition frame {slot}", self.scene))
    }
}

pub struct Cycle {
    data: Vec<u8>,
    stride: usize,
    fps: u32,
    id: [u8; 32],
}
impl Cycle {
    pub fn into_bytes(self) -> Vec<u8> {
        self.data
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }
    pub fn frames(&self) -> usize {
        self.data.len() / self.stride
    }
    pub fn frame(&self, slot: u64) -> &[u8] {
        let a = (slot % self.frames() as u64) as usize * self.stride;
        &self.data[a..a + self.stride]
    }
    pub fn fingerprint(&self) -> String {
        format!("{:x}", sha2::digest::Output::<Sha256>::from(self.id))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const A: &[u8] = b"return function(x,y,z,u,t) return 40*t,0,0,0 end";
    const B: &[u8] = b"return function(x,y,z,u,t) return 100+40*t,0,0,0 end";

    fn score(seconds: u32, a: &[u8], b: Option<&[u8]>) -> Snapshot {
        use serde_json::json;
        let mut scenes = vec![json!({"file":"a.lua", "seconds":seconds})];
        if b.is_some() {
            scenes.push(json!({"file":"b.lua", "seconds":1}));
        }
        let raw = serde_json::to_vec(&json!({"fade_ms":500,"scenes":scenes})).unwrap();
        Snapshot::resolve(&raw, |path, _| {
            Ok(if path == Path::new("a.lua") {
                a
            } else {
                b.unwrap()
            }
            .to_vec())
        })
        .unwrap()
    }
    fn map() -> Layout {
        Layout::parse(include_bytes!("../../../examples/spruce.json")).unwrap()
    }
    #[test]
    fn moving_outgoing_and_wrap() {
        let cycle = score(1, A, Some(B)).compile(&map(), 4).unwrap();
        assert_eq!(cycle.frames(), 8);
        assert_eq!(
            (0..=8).map(|k| cycle.frame(k)[1]).collect::<Vec<_>>(),
            [140, 80, 20, 30, 40, 80, 120, 130, 140]
        );
    }
    #[test]
    fn rejects_oversize_and_cancel() {
        let s = score(1, A, Some(B));
        assert!(s.render(&map(), 30, || true).is_err());
        let s = score(3500, A, Some(B));
        assert!(s.compile(&map(), 60).is_err());
    }
    #[test]
    fn state_survives_both_fade_boundaries() {
        let stateful = b"local n=0; return function() n=n+1; return n,0,0,0 end";
        let s = score(1, stateful, Some(stateful));
        let map = Layout::parse(
            br#"{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1}]}"#,
        )
        .unwrap();
        let c = s.compile(&map, 4).unwrap();
        assert_eq!(c.frame(0)[1], 9);
        assert_eq!(c.frame(4)[1], 9);
    }
    #[test]
    fn single_scene_has_no_fade() {
        let s = score(1, A, None);
        let c = s.compile(&map(), 4).unwrap();
        assert_eq!(c.frame(0)[1], 0);
        assert_eq!(c.frame(4), c.frame(0));
    }
}
