//! Compile a complete, seekable cycle off the playback thread.
mod playback;
use anyhow::{Context, Result, ensure};
use meowlights_core::{Layout, Renderer, arrival};
pub use playback::{Stats, play};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Score {
    #[serde(default)]
    fade_ms: u32,
    scenes: Vec<Scene>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    file: PathBuf,
    seconds: u32,
    #[serde(default)]
    seed: u32,
    transition: Option<Transition>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transition {
    file: PathBuf,
    feather: f64,
}

/// The exact bytes hashed are the bytes compiled, even if a file is replaced.
pub struct Snapshot {
    score: Score,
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
        let mut hash = Sha256::new();
        let raw = read(path, 256 * 1024)?;
        let score: Score = serde_json::from_slice(&raw).context("invalid score")?;
        hash.update((raw.len() as u64).to_le_bytes());
        hash.update(raw);
        ensure!(
            (1..=128).contains(&score.scenes.len()),
            "expected 1..128 scenes"
        );
        let mut assets = BTreeMap::new();
        let mut budget = 32 << 20;
        let base = path.parent().context("missing score directory")?;
        for scene in &score.scenes {
            ensure!(
                (1..=3600).contains(&scene.seconds) && score.fade_ms <= scene.seconds * 1000,
                "invalid scene length or fade"
            );
            if let Some(t) = &scene.transition {
                ensure!(
                    score.fade_ms > 0 && score.scenes.len() > 1 && t.feather > 0. && t.feather < 1.,
                    "transition needs a fade, two scenes and 0 < feather < 1"
                );
            }
            for name in std::iter::once(&scene.file).chain(scene.transition.iter().map(|t| &t.file))
            {
                ensure!(name.is_relative(), "expected a score-relative path");
                if !assets.contains_key(name) {
                    let bytes = read(&base.join(name), budget.min(8 << 20))?;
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
        let open = |s: &Scene| {
            Renderer::from_asset(map, &s.file, &self.assets[&s.file])
                .map(|(r, _)| r)
                .with_context(|| format!("load {}", s.file.display()))
        };
        let fade_ns = if scenes.len() == 1 {
            0
        } else {
            u64::from(self.score.fade_ms) * 1_000_000
        };
        // Keep the outgoing VM alive through its tail. Mix last -> first after
        // rendering the last dwell, so state is never reconstructed by seeking.
        let blend = |i: usize, mut old: Renderer<'_>, frames: &mut [u8]| -> Result<()> {
            if fade_ns == 0 {
                return Ok(());
            }
            let prev = &scenes[(i + scenes.len() - 1) % scenes.len()];
            let field = scenes[i]
                .transition
                .as_ref()
                .map(|t| arrival(map, &self.assets[&t.file]).map(|a| (a, t.feather)))
                .transpose()?;
            for (k, frame) in frames.chunks_exact_mut(stride).enumerate() {
                let ns = k as u64 * 1_000_000_000 / u64::from(fps);
                if ns >= fade_ns {
                    break;
                }
                ensure!(!cancel(), "render cancelled");
                let outgoing =
                    old.sample(u64::from(prev.seconds) * 1_000_000 + ns / 1000, prev.seed)?;
                let f = ns as f64 / fade_ns as f64;
                for (j, (dst, src)) in frame
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(outgoing.as_chunks::<4>().0)
                    .enumerate()
                {
                    let phase = match &field {
                        None => f,
                        Some((a, w)) => (f - (1. - w) * f64::from(a[j])) / w,
                    };
                    mix(dst, src, phase);
                }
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
                let us = u64::from(k) * 1_000_000 / u64::from(fps);
                data.extend_from_slice(next.sample(us, s.seed)?);
            }
            if let Some(old) = previous.replace(next) {
                blend(i, old, &mut data[start..])?;
            }
        }
        if let Some(last) = previous {
            blend(0, last, &mut data)?;
        }
        Ok(Cycle {
            data,
            stride,
            fps,
            id: self.id,
        })
    }
}
fn mix(dst: &mut [u8], old: &[u8], phase: f64) {
    let t = phase.clamp(0., 1.);
    let w = t * t * (3. - 2. * t);
    for (d, &o) in dst.iter_mut().zip(old) {
        *d = ((1. - w) * f64::from(o) + w * f64::from(*d) + 0.5) as u8;
    }
}
pub struct Cycle {
    data: Vec<u8>,
    stride: usize,
    fps: u32,
    id: [u8; 32],
}
impl Cycle {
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
