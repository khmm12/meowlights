use super::{bounded, digest, export, layout, video};
use anyhow::{Result, ensure};
use clap::Args;
use meowlights_core::Layout;
use meowlights_player::{Cycle, Snapshot, play};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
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
    #[arg(long)]
    preview: Option<PathBuf>,
    #[arg(long)]
    export: Option<PathBuf>,
}
pub fn offline(o: Offline) -> Result<Value> {
    for p in o.preview.iter().chain(&o.export) {
        ensure!(!p.try_exists()?, "output exists: {}", p.display());
    }
    ensure!(
        o.preview.is_none() || o.preview != o.export,
        "choose separate outputs"
    );
    let (map, cycle, info) = o.input.compile(|| false)?;
    if let Some(p) = o.preview {
        video::encode(&map, cycle.bytes(), o.input.fps, &p)?;
    }
    if let Some(p) = o.export {
        export::write(&p, &info, cycle.bytes(), map.leds() * 4, o.input.fps)?;
    }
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
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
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
