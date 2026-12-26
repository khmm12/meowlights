//! Plan from immutable exports. A plan authorizes one exact observed state, never a retry.
mod device;
use anyhow::{Context, Result, ensure};
pub use device::{Approval, online};
use meowlights_core::Layout;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

// Conservative allowance per allocation, not a reservation on the controller.
const OVERHEAD: u64 = 4;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    #[serde(default)]
    uploads: Vec<Upload>,
    playlist: Option<Vec<Entry>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    name: String,
    folder: PathBuf,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    upload: Option<String>,
    existing: Option<String>,
    duration: u32,
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Movie {
    unique_id: String,
    name: String,
    descriptor_type: String,
    leds_per_frame: usize,
    frames_number: u32,
    fps: u32,
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Stored {
    id: u32,
    #[serde(flatten)]
    movie: Movie,
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Inventory {
    movies: Vec<Stored>,
    available_frames: u32,
    max_capacity: u32,
    max: u32,
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Cue {
    unique_id: String,
    duration: u32,
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct Playlist {
    unique_id: String,
    name: String,
    fade_mode: String,
    fade_out_ms: u32,
    fade_in_ms: u32,
    entries: Vec<Cue>,
}
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
struct State {
    fw: String,
    max_movies: u32,
    mode: String,
    inventory: Inventory,
    playlist: Playlist,
}
struct Clip {
    movie: Movie,
    bytes: Vec<u8>,
    hash: String,
}
pub struct Bundle {
    map: Layout,
    map_hash: String,
    clips: Vec<Clip>,
    entries: Option<Vec<Entry>>,
}
fn read(p: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(p.is_file(), "expected a regular file: {}", p.display());
    let mut b = Vec::new();
    File::open(p)?.take(limit as u64 + 1).read_to_end(&mut b)?;
    ensure!(b.len() <= limit, "file exceeds budget: {}", p.display());
    Ok(b)
}
fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
// Content-addressed UUIDv8: renaming an export cannot allocate it twice.
fn uuid(map: &str, wire: &str, fps: u32) -> String {
    let mut b = Sha256::digest(format!("meowlights/wrgb8/{map}/{wire}/{fps}"));
    b[6] = (b[6] & 15) | 0x80;
    b[8] = (b[8] & 63) | 0x80;
    let h = format!("{b:X}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}
impl Bundle {
    pub fn load(recipe: &Path, capture: &[u8]) -> Result<Self> {
        let map = Layout::parse(capture)?;
        let map_hash = hash(capture);
        let spec: Recipe = serde_json::from_slice(&read(recipe, 256 << 10)?)?;
        ensure!(
            spec.uploads.len() <= 128 && (!spec.uploads.is_empty() || spec.playlist.is_some()),
            "empty or oversized recipe"
        );
        let mut clips: Vec<Clip> = Vec::new();
        let mut remaining = 64 << 20;
        for item in spec.uploads {
            let name = item.name;
            ensure!(
                !name.trim().is_empty()
                    && name.len() <= 32
                    && name.trim() == name
                    && name.bytes().all(|c| c.is_ascii_graphic() || c == b' '),
                "use a printable ASCII name, 1..32 bytes"
            );
            ensure!(
                item.folder.is_relative(),
                "expected a recipe-relative export folder"
            );
            let dir = recipe
                .parent()
                .context("missing directory")?
                .join(item.folder);
            let meta: Value =
                serde_json::from_slice(&read(&dir.join("manifest.json"), 256 << 10)?)?;
            let bytes = read(&dir.join("movie.wrgb"), remaining)?;
            remaining -= bytes.len();
            let wire = hash(&bytes);
            ensure!(
                meta["ok"] == true
                    && meta["format"] == "wrgb8"
                    && meta["simulated"] == false
                    && meta["map_sha256"] == map_hash
                    && meta["leds"] == map.leds(),
                "{name}: map mismatch or simulated export"
            );
            let fps: u32 = serde_json::from_value(meta["fps"].clone())?;
            let frames_number: u32 = serde_json::from_value(meta["frames"].clone())?;
            ensure!(
                (1..=60).contains(&fps)
                    && frames_number > 0
                    && u64::from(frames_number) * map.leds() as u64 * 4 == bytes.len() as u64
                    && meta["wire_bytes"] == bytes.len()
                    && meta["wire_sha256"] == wire,
                "{name}: invalid timing, wire size or digest"
            );
            let unique_id = uuid(&map_hash, &wire, fps);
            ensure!(
                !clips
                    .iter()
                    .any(|c| c.movie.unique_id == unique_id || c.movie.name == name),
                "duplicate upload; repeat the playlist entry instead"
            );
            let movie = Movie {
                unique_id,
                name,
                descriptor_type: "rgbw_raw".into(),
                leds_per_frame: map.leds(),
                frames_number,
                fps,
            };
            clips.push(Clip {
                movie,
                bytes,
                hash: wire,
            });
        }
        if let Some(entries) = &spec.playlist {
            ensure!(
                (1..=128).contains(&entries.len()),
                "invalid playlist length"
            );
            for e in entries {
                ensure!(
                    e.upload.is_some() != e.existing.is_some() && (1..=86400).contains(&e.duration),
                    "choose upload or existing with duration 1..86400 seconds"
                );
            }
        }
        Ok(Self {
            map,
            map_hash,
            clips,
            entries: spec.playlist,
        })
    }
    pub fn offline(&self, snapshot: &[u8]) -> Result<Value> {
        let state: State = serde_json::from_slice(snapshot)?;
        self.plan(&state, None)
    }
    fn playlist(&self, state: &State) -> Result<Playlist> {
        let mut list = state.playlist.clone();
        if let Some(entries) = &self.entries {
            list.entries.clear();
            for e in entries {
                let movie = if let Some(name) = &e.upload {
                    self.clips
                        .iter()
                        .map(|c| &c.movie)
                        .find(|m| &m.name == name)
                        .context("unknown upload name")?
                } else {
                    state
                        .inventory
                        .movies
                        .iter()
                        .map(|c| &c.movie)
                        .find(|m| Some(&m.unique_id) == e.existing.as_ref())
                        .context("unknown existing UUID")?
                };
                list.entries.push(Cue {
                    unique_id: movie.unique_id.clone(),
                    duration: e.duration,
                });
            }
        }
        Ok(list)
    }
    fn plan(&self, state: &State, pin: Option<&[u8]>) -> Result<Value> {
        state.validate(self.map.leds())?;
        let desired = self.playlist(state)?;
        let inv = &state.inventory;
        for clip in &self.clips {
            ensure!(
                !inv.movies.iter().any(|x| x
                    .movie
                    .unique_id
                    .eq_ignore_ascii_case(&clip.movie.unique_id)),
                "{} already allocated; verify it and reference its existing UUID instead",
                clip.movie.unique_id
            );
        }
        let budget = state.budget(&self.clips);
        let replace = desired != state.playlist;
        let mut report = json!({"ok":true,"offline":pin.is_none(),"map_sha256":self.map_hash,"mode":state.mode,"firmware":state.fw,"budget":budget,"replace_playlist":replace,
 "uploads":self.clips.iter().map(|c|json!({"metadata":c.movie,"wire_sha256":c.hash})).collect::<Vec<_>>(),"playlist_before":state.playlist,"playlist_after":desired});
        if let Some(profile) = pin
            && budget["fits"] == true
            && (!self.clips.is_empty() || replace)
        {
            let binding =
                serde_json::to_vec(&("meowlights/library/v1", hash(profile), state, &report))?;
            report["binding"] = json!(hash(&binding));
        }
        Ok(report)
    }
}
impl State {
    fn validate(&self, count: usize) -> Result<()> {
        let inv = &self.inventory;
        let mut ids = HashSet::new();
        let mut keys = HashSet::new();
        ensure!(
            inv.max > 1
                && self.max_movies > 1
                && inv.movies.len() <= inv.max.min(self.max_movies) as usize
                && inv.available_frames <= inv.max_capacity,
            "unsupported or inconsistent capacity"
        );
        for x in &inv.movies {
            let m = &x.movie;
            ensure!(
                ids.insert(x.id)
                    && !m.unique_id.trim().is_empty()
                    && keys.insert(m.unique_id.to_ascii_uppercase())
                    && m.leds_per_frame == count
                    && m.descriptor_type == "rgbw_raw"
                    && m.fps > 0
                    && m.frames_number > 0,
                "inconsistent movie inventory"
            );
        }
        ensure!(
            !self.playlist.unique_id.trim().is_empty()
                && self
                    .playlist
                    .entries
                    .iter()
                    .all(|e| e.duration > 0 && keys.contains(&e.unique_id.to_ascii_uppercase())),
            "inconsistent playlist"
        );
        Ok(())
    }
    fn budget(&self, clips: &[Clip]) -> Value {
        let inv = &self.inventory;
        let frames: u64 = clips.iter().map(|c| u64::from(c.movie.frames_number)).sum();
        let overhead = OVERHEAD * clips.len() as u64;
        let slots = (inv.max.min(self.max_movies) as usize).saturating_sub(inv.movies.len());
        json!({"frames":frames,"overhead":overhead,"required_frames":frames+overhead,"available_frames":inv.available_frames,"required_slots":clips.len(),"available_slots":slots,"fits":frames+overhead<=u64::from(inv.available_frames) && clips.len()<=slots})
    }
}
