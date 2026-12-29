//! Studio rendering and immutable show approvals. No network or controller operations.
mod project;
pub mod video;
use anyhow::{Context, Result, ensure};
use meowlights_core::{Layout, Renderer, Timeline};
pub use meowlights_player::{Score, Seed, Snapshot, layout_fingerprint};
pub use project::{Project, Workspace};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;
pub const DEMO: &[u8] = include_bytes!("../../../examples/spruce.json");
pub fn bounded(path: &Path) -> Result<Vec<u8>> {
    const LIMIT: usize = 8 << 20;
    let f = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    ensure!(f.metadata()?.is_file(), "expected a regular file");
    let mut data = Vec::new();
    f.take((LIMIT + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "input exceeds 8 MiB");
    Ok(data)
}
pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
pub fn save(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(parent(path))?;
    file.write_all(data)?;
    file.persist_noclobber(path)?;
    Ok(())
}
pub fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub fn layout(path: Option<&Path>) -> Result<(Layout, Value)> {
    let bytes = match path {
        Some(p) => bounded(p)?,
        None => DEMO.to_vec(),
    };
    parse_map(&bytes, path.is_none() || bytes == DEMO)
}
fn parse_map(bytes: &[u8], simulated: bool) -> Result<(Layout, Value)> {
    let layout = Layout::parse(bytes)?;
    let report = json!({
        "ok":true, "map_sha256":digest(bytes),
        "simulated":simulated,
        "surface":if layout.volume(){"3d"}else{"2d"},
        "leds":layout.leds(), "sites":layout.sites().len()
    });
    Ok((layout, report))
}

pub struct Target {
    pub map: Layout,
    pub info: Value,
}
impl Target {
    pub fn from_capture(bytes: &[u8], simulated: bool) -> Result<Self> {
        let (map, info) = parse_map(bytes, simulated)?;
        ensure!(map.leds() <= 4096, "offline limit: 4096 LEDs");
        Ok(Self { map, info })
    }
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let (map, info) = layout(path)?;
        ensure!(map.leds() <= 4096, "offline limit: 4096 LEDs");
        Ok(Self { map, info })
    }
    pub fn effect(
        &self,
        path: &Path,
        code: &[u8],
        seconds: u32,
        fps: u32,
        seed: u32,
    ) -> Result<Render> {
        let time = Timeline::new(seconds, fps)?;
        let mut info = self.info.clone();
        let (mut shader, engine) = Renderer::from_asset(&self.map, path, code)?;
        if engine == "wasm" {
            info["wasm_sha256"] = json!(digest(code));
        }
        let mut data = Vec::with_capacity(self.map.leds() * 4 * time.frames() as usize);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        for us in time.timestamps() {
            ensure!(
                std::time::Instant::now() < deadline,
                "effect render deadline exceeded"
            );
            data.extend_from_slice(shader.sample(us, seed)?);
        }
        let periodic =
            shader.sample(u64::from(seconds) * 1_000_000, seed)? == &data[..self.map.leds() * 4];
        info["endpoint_matches"] = json!(periodic);
        info["effect_sha256"] = json!(digest(code));
        info["engine"] = json!(engine);
        info["seed"] = json!(seed);
        info["abi"] = json!(1);
        Ok(self.summarize(info, data, fps))
    }
    /// Only callers with an explicit trusted local path may resolve files.
    /// A snapshot revision covers the score and exactly the assets it read.
    pub fn local_show(&self, path: &Path, fps: u32) -> Result<Render> {
        self.local_snapshot(&Snapshot::load(path)?, fps)
    }
    pub fn local_snapshot(&self, snapshot: &Snapshot, fps: u32) -> Result<Render> {
        let mut render = self.render_score(snapshot, fps)?;
        render.info["revision"] = render.info["score_sha256"].clone();
        render.info["source"] = json!("local_show");
        Ok(render)
    }
    pub fn prepare_local_show(
        &self,
        path: &Path,
        fps: u32,
        prefetch: Prefetch,
    ) -> Result<Prepared> {
        self.prepare_local_snapshot(Snapshot::load(path)?, fps, prefetch)
    }
    pub fn prepare_local_snapshot(
        &self,
        snapshot: Snapshot,
        fps: u32,
        prefetch: Prefetch,
    ) -> Result<Prepared> {
        let mut prepared = self.prepare_score(snapshot, fps, prefetch)?;
        prepared.info["revision"] = prepared.info["score_sha256"].clone();
        prepared.info["source"] = json!("local_show");
        Ok(prepared)
    }
    fn prepare_score(&self, snapshot: Snapshot, fps: u32, prefetch: Prefetch) -> Result<Prepared> {
        snapshot.smoke_test(&self.map, fps)?;
        let seconds = snapshot.seconds();
        let frames = seconds as usize * fps as usize;
        let stride = self.map.leds() * 4;
        let prefetch_frames = prefetch.frames(fps);
        let bytes = snapshot.asset_bytes() + (prefetch_frames + 3) * stride;
        let mut info = self.info.clone();
        info["score_sha256"] = json!(snapshot.fingerprint());
        info["format"] = json!("wrgb8");
        info["fps"] = json!(fps);
        info["frames"] = json!(frames);
        info["seconds"] = json!(seconds);
        info["wire_bytes"] = json!(frames * stride);
        info["streaming"] = json!(true);
        info["prefetch_frames"] = json!(prefetch_frames);
        Ok(Prepared {
            snapshot,
            fps,
            info,
            frames,
            prefetch_frames,
            bytes,
        })
    }
    fn render_score(&self, snapshot: &Snapshot, fps: u32) -> Result<Render> {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(60);
        let cycle = snapshot.render(&self.map, fps, || Instant::now() >= deadline)?;
        let mut info = self.info.clone();
        info["score_sha256"] = json!(cycle.fingerprint());
        Ok(self.summarize(info, cycle.into_bytes(), fps))
    }
    fn summarize(&self, mut info: Value, data: Vec<u8>, fps: u32) -> Render {
        let size = self.map.leds() * 4;
        let frames = data.len() / size;
        let mut deltas = Vec::with_capacity(frames);
        let mut lit = 0usize;
        let mut jump = 0f64;
        let mut peak = 0f64;
        let mut prev = &data[data.len() - size..];
        for frame in data.chunks_exact(size) {
            // Peak channel per lamp is a code-space proxy, not photometry.
            let energy = |f: &[u8]| {
                f.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u64::from(*p.iter().max().unwrap()))
                    .sum::<u64>()
            };
            let level = energy(frame);
            let scale = 255. * self.map.leds() as f64;
            peak = peak.max(level as f64 / scale);
            jump = jump.max(level.abs_diff(energy(prev)) as f64 / scale);
            lit += frame
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p.iter().any(|&v| v >= 16))
                .count();
            deltas.push(
                frame
                    .iter()
                    .zip(prev)
                    .map(|(x, y)| u64::from(x.abs_diff(*y)))
                    .sum::<u64>() as f64
                    / size as f64,
            );
            prev = frame;
        }
        let seam = deltas[0];
        deltas.sort_by(f64::total_cmp);
        let median = deltas[frames / 2];
        let motion = deltas[frames - 1] > 0.;
        let fields = json!({"format":"wrgb8","fps":fps,"frames":frames,"seconds":frames/fps as usize,
            "wire_bytes":data.len(),"wire_sha256":digest(&data),"motion":motion,"median_delta":median,
            "seam_delta":seam,"check_loop":!motion || info["endpoint_matches"]==false || seam>2.0_f64.max(median*4.),
            "lit_fraction":lit as f64/(frames*self.map.leds()) as f64,"peak_level":peak,"max_level_jump":jump});
        if let (Value::Object(report), Value::Object(fields)) = (&mut info, fields) {
            report.extend(fields);
        }
        Render { info, data, fps }
    }
}

pub struct Render {
    pub info: Value,
    pub data: Vec<u8>,
    pub fps: u32,
}

/// A checked server approval. Projected wire bytes are not retained.
pub struct Prepared {
    pub snapshot: Snapshot,
    pub fps: u32,
    pub info: Value,
    pub frames: usize,
    pub prefetch_frames: usize,
    bytes: usize,
}
impl Prepared {
    /// Retained asset bytes plus prefetch and scratch frame storage.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Prefetch(u32);
impl Default for Prefetch {
    fn default() -> Self {
        Self(2000)
    }
}
impl Prefetch {
    pub fn from_millis(ms: u32) -> Result<Self> {
        ensure!(
            (50..=10000).contains(&ms),
            "prefetch must be between 50ms and 10s"
        );
        Ok(Self(ms))
    }
    pub fn millis(self) -> u32 {
        self.0
    }
    pub fn frames(self, fps: u32) -> usize {
        (u64::from(self.0) * u64::from(fps)).div_ceil(1000).max(2) as usize
    }
}
