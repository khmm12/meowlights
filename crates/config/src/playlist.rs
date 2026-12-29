//! Compile a portable or installation-bound playlist without opening paths.
use super::document;
use super::{Program, Track};
use crate::valid_target;
use anyhow::{Context, Result, ensure};
use base64::{Engine, encoded_len, engine::general_purpose::STANDARD};
use meowlights_studio::{Project, Seed, Snapshot, Target, digest, layout_fingerprint};
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

const MAX_PROJECT: usize = 8 << 20;
const MAX_SCENES: usize = 128;
const MAX_SECONDS: u32 = 3600;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Playlist {
    version: u32,
    #[serde(default, rename = "name", deserialize_with = "present")]
    _name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    transition: Option<Transition>,
    #[serde(default, deserialize_with = "present")]
    layout: Option<String>,
    scenes: Vec<Scene>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    #[serde(default, deserialize_with = "present")]
    effect: Option<String>,
    #[serde(default, deserialize_with = "present")]
    recording: Option<String>,
    #[serde(default, deserialize_with = "present")]
    fps: Option<u32>,
    duration: String,
    #[serde(default, deserialize_with = "present")]
    seed: Option<Seed>,
    #[serde(default, deserialize_with = "present")]
    transition: Option<Transition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transition {
    #[serde(rename = "type", default, deserialize_with = "present")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "present")]
    duration: Option<String>,
    #[serde(default, deserialize_with = "present")]
    feather: Option<f64>,
}

// Optional fields may be omitted, but an explicitly supplied value must have
// the field's type (in particular, null is not a transition or duration).
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Default)]
enum Mode {
    #[default]
    Cut,
    Crossfade,
    Mask(String),
    Shader(String),
}

#[derive(Default)]
struct Rule {
    mode: Mode,
    ms: Option<u32>,
    feather: Option<f64>,
}

#[derive(Serialize)]
struct ResolvedScene {
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<String>,
    seconds: u32,
    seed: Seed,
    fade_ms: u32,
    transition: Option<ResolvedTransition>,
}

#[derive(Serialize)]
struct ResolvedTransition {
    file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    feather: Option<f64>,
}

fn integer_suffix(raw: &str, suffix: &str) -> Option<u32> {
    let digits = raw.strip_suffix(suffix)?;
    if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

pub(super) fn integer_duration_ms(raw: &str) -> Option<u32> {
    integer_suffix(raw, "ms").or_else(|| integer_suffix(raw, "s")?.checked_mul(1000))
}

impl Rule {
    fn resolve(
        transition: &Transition,
        inherited: Option<&str>,
        assets: &mut Assets<impl FnMut(&str) -> Result<Option<Vec<u8>>>>,
        path: &str,
    ) -> Result<Self> {
        let kind = transition
            .kind
            .as_deref()
            .or(inherited)
            .with_context(|| format!("{path}.type: no transition type to inherit"))?;
        let ms = transition
            .duration
            .as_deref()
            .map(|raw| {
                integer_duration_ms(raw)
                    .filter(|&ms| ms <= MAX_SECONDS * 1000)
                    .with_context(|| {
                        format!("{path}.duration: expected integer ms or s, at most 1 hour")
                    })
            })
            .transpose()?;
        let mode = match kind {
            "cut" => Mode::Cut,
            "crossfade" => Mode::Crossfade,
            _ => {
                let file = assets.resolve(kind, Family::Transition, &format!("{path}.type"))?;
                if file.ends_with(".shader.lua") || file.ends_with(".shader.wasm") {
                    Mode::Shader(file)
                } else {
                    Mode::Mask(file)
                }
            }
        };
        if let Some(feather) = transition.feather {
            ensure!(
                matches!(mode, Mode::Mask(_)),
                "{path}.feather: only allowed for a mask"
            );
            ensure!(
                feather > 0. && feather < 1.,
                "{path}.feather: expected 0 < feather < 1"
            );
        }
        Ok(Self {
            ms: if matches!(mode, Mode::Cut) { None } else { ms },
            mode,
            feather: transition.feather,
        })
    }

    fn incoming(
        &self,
        default: &Self,
        scene_seconds: u32,
        path: &str,
    ) -> Result<(u32, Option<ResolvedTransition>)> {
        if matches!(self.mode, Mode::Cut) {
            return Ok((0, None));
        }
        let ms = self.ms.or(default.ms).unwrap_or_default();
        ensure!(
            (1..=scene_seconds * 1000).contains(&ms),
            "{path}.duration: expected a positive duration no longer than the incoming scene"
        );
        let transition = match &self.mode {
            Mode::Cut | Mode::Crossfade => None,
            Mode::Mask(file) => Some(ResolvedTransition {
                file: file.clone(),
                feather: Some(self.feather.or(default.feather).unwrap_or(0.25)),
            }),
            Mode::Shader(file) => Some(ResolvedTransition {
                file: file.clone(),
                feather: None,
            }),
        };
        Ok((ms, transition))
    }
}

#[derive(Clone, Copy)]
enum Family {
    Effect,
    Recording,
    Transition,
}

struct Assets<F> {
    read: F,
    files: BTreeMap<String, (String, Vec<u8>)>,
    remaining: usize,
}

impl<F: FnMut(&str) -> Result<Option<Vec<u8>>>> Assets<F> {
    fn resolve(&mut self, id: &str, family: Family, field: &str) -> Result<String> {
        ensure!(valid_target(id), "{field}: invalid asset ID {id:?}");
        let (dir, suffixes): (_, &[_]) = match family {
            Family::Effect => ("effects", &[".lua", ".wasm"]),
            Family::Recording => ("recordings", &[".wrgb"]),
            Family::Transition => (
                "transitions",
                &[".lua", ".wasm", ".shader.lua", ".shader.wasm"],
            ),
        };
        let base = format!("{dir}/{id}");
        if let Some((file, _)) = self.files.get(&base) {
            return Ok(file.clone());
        }
        let mut found = None;
        for suffix in suffixes {
            let key = format!("{base}{suffix}");
            if let Some(code) = (self.read)(&key).with_context(|| format!("{field}: read {key}"))? {
                ensure!(found.is_none(), "{field}: ambiguous asset {base}");
                found = Some((*suffix, key, code));
            }
        }
        let (suffix, key, code) =
            found.with_context(|| format!("{field}: missing asset {base}"))?;
        let file = if matches!(family, Family::Transition) && !suffix.starts_with(".shader.") {
            format!("{id}.mask{suffix}")
        } else {
            format!("{id}{suffix}")
        };
        if !matches!(family, Family::Recording) {
            self.charge_code(&key, &code)
                .with_context(|| format!("{field}: {key}"))?;
        }
        self.files.insert(base, (file.clone(), code));
        Ok(file)
    }

    fn charge_code(&mut self, key: &str, code: &[u8]) -> Result<()> {
        let lua = key.ends_with(".lua");
        let len = if lua {
            ensure!(
                code.len() <= 256 << 10 && !code.contains(&0),
                "expected text Lua, <=256 KiB"
            );
            code.len()
        } else {
            ensure!(code.starts_with(b"\0asm"), "expected WASM magic");
            encoded_len(code.len(), true).context("project exceeds 8 MiB")?
        };
        self.remaining = self
            .remaining
            .checked_sub(len)
            .context("project exceeds 8 MiB")?;
        if lua {
            std::str::from_utf8(code).context("expected UTF-8 Lua")?;
        }
        Ok(())
    }
}

// Check the full encoded project (including Lua escapes and JSON overhead)
// before allocating its output buffer.
#[derive(Default)]
struct JsonSize(usize);
impl Write for JsonSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        if self.0 > MAX_PROJECT {
            return Err(io::Error::other("project exceeds 8 MiB"));
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn compile(
    bytes: &[u8],
    read: impl FnMut(&str) -> Result<Option<Vec<u8>>>,
) -> Result<Track> {
    let playlist: Playlist = document::parse(bytes)?;
    ensure!(
        playlist.version == 1,
        "version: expected playlist version 1"
    );
    ensure!(
        (1..=MAX_SCENES).contains(&playlist.scenes.len()),
        "scenes: expected 1..128 scenes"
    );
    let mut assets = Assets {
        read,
        files: BTreeMap::new(),
        remaining: MAX_PROJECT,
    };
    let default = playlist
        .transition
        .as_ref()
        .map(|t| Rule::resolve(t, None, &mut assets, "transition"))
        .transpose()?
        .unwrap_or_default();
    let mut total = 0;
    let mut scenes = Vec::with_capacity(playlist.scenes.len());
    for (i, scene) in playlist.scenes.iter().enumerate() {
        let seconds = integer_suffix(&scene.duration, "s")
            .filter(|s| (1..=MAX_SECONDS).contains(s))
            .with_context(|| {
                format!("scenes[{i}].duration: expected 1..3600 whole seconds (e.g. 2s)")
            })?;
        total += seconds;
        ensure!(
            total <= MAX_SECONDS,
            "scenes[{i}].duration: playlist exceeds 1 hour"
        );
        let file = match (&scene.effect, &scene.recording, scene.fps, scene.seed) {
            (Some(id), None, None, _) => {
                assets.resolve(id, Family::Effect, &format!("scenes[{i}].effect"))?
            }
            (None, Some(id), Some(1..=240), None) => {
                assets.resolve(id, Family::Recording, &format!("scenes[{i}].recording"))?
            }
            _ => anyhow::bail!(
                "scenes[{i}]: expected effect with optional seed or recording with fps (1..240)"
            ),
        };
        let path = format!("scenes[{i}].transition");
        let rule = scene
            .transition
            .as_ref()
            .map(|t| {
                let inherited = playlist.transition.as_ref().and_then(|d| d.kind.as_deref());
                Rule::resolve(t, inherited, &mut assets, &path)
            })
            .transpose()?;
        let (fade_ms, transition) = if playlist.scenes.len() == 1 {
            (0, None)
        } else {
            rule.as_ref()
                .unwrap_or(&default)
                .incoming(&default, seconds, &path)?
        };
        scenes.push(ResolvedScene {
            file,
            seconds,
            seed: scene.seed.unwrap_or_default(),
            fps: scene.fps,
            layout: scene.fps.and(playlist.layout.clone()),
            fade_ms,
            transition,
        });
    }

    let used: BTreeSet<_> = scenes
        .iter()
        .flat_map(|scene| {
            std::iter::once(&scene.file).chain(scene.transition.iter().map(|t| &t.file))
        })
        .collect();
    ensure!(used.len() <= 128, "project exceeds 128 assets");
    let files: BTreeMap<_, _> = assets
        .files
        .into_values()
        .filter(|(file, _)| used.contains(file))
        .collect();
    #[derive(Serialize)]
    struct ResolvedPlaylist {
        fade_ms: u32,
        scenes: Vec<ResolvedScene>,
    }
    #[derive(Serialize)]
    struct PortableProject {
        version: u32,
        effects: BTreeMap<String, String>,
        playlist: ResolvedPlaylist,
    }
    let recorded = scenes.iter().any(|s| s.fps.is_some());
    ensure!(
        recorded == playlist.layout.is_some(),
        "layout is required only for recorded playlists"
    );
    let score = ResolvedPlaylist { fade_ms: 0, scenes };
    if let Some(layout) = playlist.layout {
        ensure!(
            meowlights_protocol::valid_digest(&layout),
            "invalid layout fingerprint"
        );
        let key = format!("layouts/{layout}.json");
        let capture =
            (assets.read)(&key)?.with_context(|| format!("missing original capture {key}"))?;
        let target = Target::from_capture(&capture, false)?;
        ensure!(
            layout_fingerprint(&target.map) == layout,
            "wrong original capture"
        );
        let raw = serde_json::to_vec(&score)?;
        let size = raw.len() + capture.len() + files.values().map(Vec::len).sum::<usize>();
        let snapshot = Snapshot::from_local_assets(&raw, &files)?;
        return Ok(Track {
            revision: snapshot.fingerprint(),
            seconds: total.into(),
            size,
            program: Program::Local { snapshot, target },
        });
    }
    let effects = files
        .into_iter()
        .map(|(name, bytes)| {
            let source = if name.ends_with(".lua") {
                String::from_utf8(bytes)?
            } else {
                STANDARD.encode(bytes)
            };
            Ok((name, source))
        })
        .collect::<Result<_>>()?;
    let project = PortableProject {
        version: 1,
        effects,
        playlist: score,
    };
    let mut size = JsonSize::default();
    serde_json::to_writer_pretty(&mut size, &project)?;
    let mut raw = Vec::with_capacity(size.0);
    serde_json::to_writer_pretty(&mut raw, &project)?;
    let project = Project::parse(&raw)?;
    let canonical = project.canonical()?;
    Ok(Track {
        revision: digest(&canonical),
        seconds: project.seconds()?,
        size: canonical.len(),
        program: Program::Portable(project),
    })
}

#[cfg(test)]
mod tests;
