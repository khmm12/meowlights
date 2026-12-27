use super::{bounded, digest, export, layout, video};
use anyhow::{Result, ensure};
use clap::Args;
use meowlights_core::Layout;
use meowlights_player::{Cycle, Snapshot, play};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::atomic::Ordering, time::Duration};
#[derive(Args)]
struct Input {
    /// Trusted local score; asset paths are relative to its directory
    score: PathBuf,
    #[arg(long)]
    map: Option<PathBuf>,
    #[arg(long, default_value_t = 30)]
    fps: u32,
}
impl Input {
    fn compile(&self, cancel: impl Fn() -> bool) -> Result<(Layout, Cycle, Value)> {
        let (map, mut info) = layout(self.map.as_deref())?;
        let cycle = Snapshot::load(&self.score)?.render(&map, self.fps, cancel)?;
        info["format"] = json!("wrgb8");
        info["fps"] = json!(self.fps);
        info["frames"] = json!(cycle.frames());
        info["seconds"] = json!(cycle.frames() / self.fps as usize);
        info["wire_bytes"] = json!(cycle.bytes().len());
        info["wire_sha256"] = json!(digest(cycle.bytes()));
        info["score_sha256"] = json!(cycle.fingerprint());
        Ok((map, cycle, info))
    }
}
#[derive(Args)]
pub struct Offline {
    #[command(flatten)]
    input: Input,
    #[command(flatten)]
    output: Output,
}
#[derive(Args)]
pub struct Output {
    /// Encode a fixed-camera MP4 to a new file
    #[arg(long)]
    preview: Option<PathBuf>,
    /// Export wire frames and a manifest to a new directory
    #[arg(long)]
    export: Option<PathBuf>,
}
impl Output {
    pub fn check(&self) -> Result<()> {
        for path in self.preview.iter().chain(&self.export) {
            ensure!(!path.try_exists()?, "output exists: {}", path.display());
        }
        ensure!(
            self.preview.is_none() || self.preview != self.export,
            "choose separate outputs"
        );
        Ok(())
    }

    pub fn write(self, map: &Layout, data: &[u8], fps: u32, info: &Value) -> Result<()> {
        if let Some(path) = self.preview {
            video::encode(map, data, fps, &path)?;
        }
        if let Some(path) = self.export {
            export::write(&path, info, data, map.leds() * 4, fps)?;
        }
        Ok(())
    }
}
pub fn offline(o: Offline) -> Result<Value> {
    o.output.check()?;
    let (map, cycle, info) = o.input.compile(|| false)?;
    o.output.write(&map, cycle.bytes(), o.input.fps, &info)?;
    Ok(info)
}
#[derive(Args)]
pub struct Serve {
    #[command(flatten)]
    input: Input,
    /// Stop after N seconds of playback (default: until interrupted)
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..=86400))]
    duration: Option<u64>,
    /// Explicitly take over a pinned Gen II RGBW controller in playlist mode
    #[arg(long, requires = "map")]
    device: Option<PathBuf>,
}
pub fn serve(o: Serve) -> Result<Value> {
    let stop = super::shutdown_flag()?;
    let (map, cycle, initial) = o.input.compile(|| stop.load(Ordering::Acquire))?;
    let limit = o.duration.map(Duration::from_secs);
    let live = o.device.is_some();
    ensure!(!stop.load(Ordering::Acquire), "cancelled before playback");
    let stats = if let Some(profile) = o.device {
        ensure!(
            initial["simulated"] == false,
            "a saved device map is required"
        );
        let config = bounded(&profile)?;
        let first = cycle.frame(0).to_vec();
        meowlights_twinkly::stream(&config, &map, &first, &stop, |sender| {
            play(&o.input.score, &map, cycle, &stop, limit, |frame| {
                sender.send(frame)
            })
        })?
    } else {
        eprintln!("dry run; no device access");
        play(&o.input.score, &map, cycle, &stop, limit, |frame| {
            std::hint::black_box(frame);
            Ok(())
        })?
    };
    Ok(
        json!({"ok":true,"initial":initial,"live":live,"frames_processed":stats.sent,"skipped":stats.skipped,"max_gap_us":stats.max_gap_us,"reloads":stats.reloads}),
    )
}
