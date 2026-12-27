//! Compile a complete, seekable cycle off the playback thread.
mod playback;
mod recording;
#[cfg(test)]
mod recording_tests;
mod transition;
#[cfg(test)]
mod transition_tests;
use anyhow::{Context, Result, ensure};
use meowlights_core::{Layout, Renderer};
pub use playback::{FrozenCycle, Stats, play, play_frozen, play_frozen_observed};
use recording::Recording;
pub use recording::layout_fingerprint;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
pub use transition::TransitionAsset;
use transition::{Blend, Transition};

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
    seed: u32,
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
    seed: u32,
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
    Effect(Renderer<'a>),
    Recording(Recording<'a>),
}
impl Source<'_> {
    fn sample(&mut self, ns: u64, seed: u32) -> Result<&[u8]> {
        match self {
            Self::Effect(effect) => effect.sample(ns / 1000, seed),
            Self::Recording(recording) => Ok(recording.sample(ns)),
        }
    }
}

/// The exact bytes hashed are the bytes compiled, even if a file is replaced.
pub struct Snapshot {
    score: FileScore,
    assets: BTreeMap<PathBuf, Vec<u8>>,
    id: [u8; 32],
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
                    assets.insert(name.clone(), bytes);
                }
            }
        }
        Ok(Self {
            score,
            assets,
            id: hash.finalize().into(),
        })
    }
    pub fn compile(&self, map: &Layout, fps: u32) -> Result<Cycle> {
        self.render(map, fps, || false)
    }
    pub fn render(&self, map: &Layout, fps: u32, cancel: impl Fn() -> bool) -> Result<Cycle> {
        ensure!(
            (1..=60).contains(&fps) && map.leds() <= 4096,
            "expected 1..60 fps and at most 4096 LEDs"
        );
        let scenes = &self.score.scenes;
        let seconds: u64 = scenes.iter().map(|s| u64::from(s.seconds)).sum();
        let stride = map.leds() * 4;
        let bytes = seconds * u64::from(fps) * stride as u64;
        ensure!(
            seconds <= 3600 && bytes <= 64 << 20,
            "cycle exceeds 1 hour or 64 MiB"
        );
        let mut data = Vec::with_capacity(bytes as usize);
        let mut layout = None;
        let mut open = |s: &FileScene| {
            let bytes = &self.assets[&s.file];
            match (s.fps, &s.layout) {
                (Some(rate), Some(expected)) => {
                    ensure!(
                        layout.get_or_insert_with(|| layout_fingerprint(map)) == expected,
                        "recording requires its exact layout: {}",
                        s.file.display()
                    );
                    Recording::new(map, bytes, rate).map(Source::Recording)
                }
                _ => Renderer::from_asset(map, &s.file, bytes).map(|(r, _)| Source::Effect(r)),
            }
            .with_context(|| format!("load {}", s.file.display()))
        };
        // Keep the outgoing source alive through its tail. Mix last -> first after
        // rendering the last dwell, so state is never reconstructed by seeking.
        let blend = |i: usize, mut old: Source<'_>, frames: &mut [u8]| -> Result<()> {
            let scene = &scenes[i];
            let fade_ns = u64::from(scene.fade_ms(self.score.fade_ms)) * 1_000_000;
            if fade_ns == 0 || scenes.len() == 1 {
                return Ok(());
            }
            ensure!(!cancel(), "render cancelled");
            let prev = &scenes[(i + scenes.len() - 1) % scenes.len()];
            let mut effect = match &scene.transition {
                Some(t) => t.open(map, &self.assets[&t.file])?,
                None => Blend::Crossfade,
            };
            for (k, frame) in frames.chunks_exact_mut(stride).enumerate() {
                let ns = k as u64 * 1_000_000_000 / u64::from(fps);
                if ns >= fade_ns {
                    break;
                }
                ensure!(!cancel(), "render cancelled");
                let outgoing =
                    old.sample(u64::from(prev.seconds) * 1_000_000_000 + ns, prev.seed)?;
                effect
                    .apply(ns as f64 / fade_ns as f64, outgoing, frame)
                    .with_context(|| format!("scenes[{i}].transition frame {k}"))?;
            }
            Ok(())
        };
        let mut previous = None;
        for (i, s) in scenes.iter().enumerate() {
            ensure!(!cancel(), "render cancelled");
            let mut next = open(s)?;
            let start = data.len();
            for k in 0..s.seconds * fps {
                ensure!(!cancel(), "render cancelled");
                let ns = u64::from(k) * 1_000_000_000 / u64::from(fps);
                data.extend_from_slice(next.sample(ns, s.seed)?);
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
    fn score() -> Snapshot {
        Snapshot{score:serde_json::from_str(r#"{"fade_ms":500,"scenes":[{"file":"a.lua","seconds":1},{"file":"b.lua","seconds":1}]}"#).unwrap(),assets:[("a.lua".into(),b"return function(x,y,z,u,t) return 40*t,0,0,0 end".to_vec()),("b.lua".into(),b"return function(x,y,z,u,t) return 100+40*t,0,0,0 end".to_vec())].into(),id:[0;32]}
    }
    fn map() -> Layout {
        Layout::parse(include_bytes!("../../../examples/spruce.json")).unwrap()
    }
    #[test]
    fn moving_outgoing_and_wrap() {
        let cycle = score().compile(&map(), 4).unwrap();
        assert_eq!(cycle.frames(), 8);
        assert_eq!(
            (0..=8).map(|k| cycle.frame(k)[1]).collect::<Vec<_>>(),
            [140, 80, 20, 30, 40, 80, 120, 130, 140]
        );
    }
    #[test]
    fn rejects_oversize_and_cancel() {
        let mut s = score();
        assert!(s.render(&map(), 30, || true).is_err());
        s.score.scenes[0].seconds = 3500;
        assert!(s.compile(&map(), 60).is_err());
    }
    #[test]
    fn state_survives_both_fade_boundaries() {
        let mut s = score();
        for source in s.assets.values_mut() {
            *source = b"local n=0; return function() n=n+1; return n,0,0,0 end".to_vec();
        }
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
        let mut s = score();
        s.score.scenes.pop();
        let c = s.compile(&map(), 4).unwrap();
        assert_eq!(c.frame(0)[1], 0);
        assert_eq!(c.frame(4), c.frame(0));
    }
}
