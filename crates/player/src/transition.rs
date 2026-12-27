use anyhow::{Context, Result, ensure};
use meowlights_core::{Layout, Shader, arrival, mask};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Reserved suffixes for portable transition assets.
pub enum TransitionAsset {
    Mask,
    Shader,
}
impl TransitionAsset {
    pub fn of(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        if name.ends_with(".shader.lua") || name.ends_with(".shader.wasm") {
            Some(Self::Shader)
        } else if name.ends_with(".mask.lua") || name.ends_with(".mask.wasm") {
            Some(Self::Mask)
        } else {
            None
        }
    }
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Transition {
    pub file: PathBuf,
    #[serde(
        default,
        deserialize_with = "feather",
        skip_serializing_if = "Option::is_none"
    )]
    feather: Option<f64>,
}

fn feather<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    // Omission means there is no feather; an explicit null is not a number.
    f64::deserialize(d).map(Some)
}

impl Transition {
    fn is_shader(&self) -> bool {
        matches!(
            TransitionAsset::of(&self.file),
            Some(TransitionAsset::Shader)
        )
    }

    pub fn check(&self) -> Result<()> {
        if self.is_shader() {
            ensure!(self.feather.is_none(), "shader must not specify feather");
        } else {
            ensure!(
                self.feather.is_some_and(|w| w > 0. && w < 1.),
                "mask needs 0 < feather < 1"
            );
        }
        Ok(())
    }

    pub fn open<'a>(&self, map: &'a Layout, code: &[u8]) -> Result<Blend<'a>> {
        let effect = if let Some(w) = self.feather {
            let field = if TransitionAsset::of(&self.file).is_none() && code.starts_with(b"\0asm") {
                // Trusted scores historically accepted binary masks under any filename.
                arrival(map, code)
            } else {
                mask(map, &self.file, code)
            };
            field.map(|a| Blend::Mask(a, w))
        } else {
            Shader::open(map, &self.file, code).map(|shader| Blend::Shader(Box::new(shader)))
        };
        effect.with_context(|| format!("load transition {}", self.file.display()))
    }
}

pub(super) enum Blend<'a> {
    Crossfade,
    Mask(Vec<f32>, f64),
    Shader(Box<Shader<'a>>),
}
impl Blend<'_> {
    /// The caller leaves all incoming frames at/after the fade end untouched.
    pub fn apply(&mut self, p: f64, from: &[u8], to: &mut [u8]) -> Result<()> {
        match self {
            Self::Crossfade => mix(to, from, p),
            Self::Mask(arrival, w) => {
                let w = *w;
                for ((dst, src), &a) in to
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(from.as_chunks::<4>().0)
                    .zip(arrival.iter())
                {
                    mix(dst, src, (p - (1. - w) * f64::from(a)) / w);
                }
            }
            Self::Shader(_) if p == 0. => to.copy_from_slice(from),
            Self::Shader(shader) => shader.blend(p, from, to)?,
        }
        Ok(())
    }
}

pub(super) fn mix(dst: &mut [u8], old: &[u8], phase: f64) {
    let t = phase.clamp(0., 1.);
    let w = t * t * (3. - 2. * t);
    for (d, &o) in dst.iter_mut().zip(old) {
        *d = ((1. - w) * f64::from(o) + w * f64::from(*d) + 0.5) as u8;
    }
}
